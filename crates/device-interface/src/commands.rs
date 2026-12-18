//! The command set (`crates/command-declarations/src/lib.rs`): root command
//! declarations paired with the handler of each `rpc` leaf. Everything that
//! reads the tree, the manifest a runner receives and the capability index
//! the model reads, sees only the declarations.

use std::{collections::HashMap, rc::Rc};

use jush_command_declarations::{
    CapabilityIndex, Group, Leaf, LeafKind, NativeOperation, Node, check_input_subset,
    render_index,
};

use crate::{RpcError, RpcHandler, RpcInvocation, RpcPort, reserved::is_reserved};

/// A command tree's declarations, the handlers of its `rpc` leaves by path,
/// and the first thing its builders refused: what a builder hands a
/// [`CommandSet`].
pub struct Declared {
    pub(crate) tree: Node<NativeOperation>,
    /// Each handler under its leaf's path, the tree's own name first.
    pub(crate) handlers: Vec<(Vec<String>, Rc<dyn RpcHandler>)>,
    pub(crate) error: Option<String>,
}

impl Declared {
    /// `tree`, every `rpc` leaf of it handled by `handler`, which tells the
    /// leaves apart by the invocation's path: how declarations that arrive
    /// as data, such as a plugin's, are served.
    pub fn served(tree: Node<NativeOperation>, handler: Rc<dyn RpcHandler>) -> Self {
        let mut handlers = Vec::new();
        let mut path = Vec::new();
        walk_leaves(&tree, &mut path, &mut |path, leaf| {
            if leaf.kind == LeafKind::Rpc {
                handlers.push((path.to_vec(), handler.clone()));
            }
            Ok(())
        })
        .expect("a visit that refuses nothing ends without an error");
        Self {
            tree,
            handlers,
            error: None,
        }
    }
}

/// A declaration the command set refuses; the text names the command and,
/// when a field is at fault, the field.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct RegisterError(String);

/// The root Jush's own command groups sit under, as `jush browser`; each of
/// its groups, like every other root that is a group, is a top-level group.
pub const JUSH_ROOT: &str = "jush";

/// Root commands, in the order they were registered, and the handler of
/// every `rpc` leaf.
#[derive(Clone, Default)]
pub struct CommandSet {
    roots: Vec<Node<NativeOperation>>,
    handlers: HashMap<Vec<String>, Rc<dyn RpcHandler>>,
}

impl CommandSet {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a root command. It is refused, and the set unchanged, when its
    /// name is reserved or taken, when the tree breaks a declaration rule or
    /// the input subset, or when an `rpc` leaf has no handler.
    pub fn register(&mut self, root: impl Into<Declared>) -> Result<(), RegisterError> {
        let declared = root.into();
        let name = declared.tree.name().to_owned();
        if is_reserved(&name) {
            return Err(RegisterError(format!(
                "command \"{name}\" is reserved for shell and system commands"
            )));
        }
        if self.roots.iter().any(|root| root.name() == name) {
            return Err(RegisterError(format!(
                "command \"{name}\" is already registered"
            )));
        }
        check(&declared)?;
        self.handlers.extend(declared.handlers);
        self.roots.push(declared.tree);
        Ok(())
    }

    /// Places `node` in the group at `parent`, a path from a root, in place
    /// of the child with its name or after the others. The root is checked
    /// again as a whole and stays as it was when it is refused.
    pub fn graft(
        &mut self,
        parent: &[&str],
        node: impl Into<Declared>,
    ) -> Result<(), RegisterError> {
        let declared = node.into();
        let named = parent.join(" ");
        let (root_name, below) = parent
            .split_first()
            .ok_or_else(|| RegisterError("a graft names its parent group".into()))?;
        let index = self
            .roots
            .iter()
            .position(|root| root.name() == *root_name)
            .ok_or_else(|| RegisterError(format!("command \"{root_name}\" is not registered")))?;
        let mut root = self.roots[index].clone();
        let group = group_mut(&mut root, below)
            .ok_or_else(|| RegisterError(format!("\"{named}\" is not a group")))?;
        let name = declared.tree.name().to_owned();
        group.disabled.remove(&name);
        match group
            .subcommands
            .iter_mut()
            .find(|child| child.name() == name)
        {
            Some(child) => *child = declared.tree,
            None => group.subcommands.push(declared.tree),
        }
        let prefix: Vec<String> = parent.iter().map(|name| (*name).to_owned()).collect();
        let replaced = [prefix.clone(), vec![name]].concat();
        let in_root = |path: &Vec<String>| path.first().map(String::as_str) == Some(*root_name);
        let handlers: Vec<_> = self
            .handlers
            .iter()
            .filter(|(path, _)| in_root(path) && !path.starts_with(&replaced))
            .map(|(path, handler)| (path.clone(), handler.clone()))
            .chain(
                declared
                    .handlers
                    .into_iter()
                    .map(|(path, handler)| ([prefix.clone(), path].concat(), handler)),
            )
            .collect();
        let grafted = Declared {
            tree: root,
            handlers,
            error: declared.error,
        };
        check(&grafted)?;
        self.handlers.retain(|path, _| !in_root(path));
        self.handlers.extend(grafted.handlers);
        self.roots[index] = grafted.tree;
        Ok(())
    }

    /// Removes subcommand `name` (if present) from the group at `parent` and
    /// records `reason` in `disabled` so invoking it fails directly without
    /// listing it in `--help`.
    pub fn disable_subcommand(
        &mut self,
        parent: &[&str],
        name: impl Into<String>,
        reason: impl Into<String>,
    ) -> Result<(), RegisterError> {
        let name = name.into();
        let named = parent.join(" ");
        let (root_name, below) = parent
            .split_first()
            .ok_or_else(|| RegisterError("disable_subcommand names its parent group".into()))?;
        let index = self
            .roots
            .iter()
            .position(|root| root.name() == *root_name)
            .ok_or_else(|| RegisterError(format!("command \"{root_name}\" is not registered")))?;
        let mut root = self.roots[index].clone();
        let group = group_mut(&mut root, below)
            .ok_or_else(|| RegisterError(format!("\"{named}\" is not a group")))?;
        group.subcommands.retain(|child| child.name() != name);
        group.disabled.insert(name.clone(), reason.into());
        let prefix: Vec<String> = parent.iter().map(|part| (*part).to_owned()).collect();
        let removed = [prefix, vec![name]].concat();
        self.handlers.retain(|path, _| !path.starts_with(&removed));
        self.roots[index] = root;
        Ok(())
    }

    /// The commands whose leaf paths `keep` accepts; a group left without
    /// subcommands goes too.
    pub fn filter(&self, keep: impl Fn(&[String]) -> bool) -> CommandSet {
        let mut filtered = CommandSet::new();
        for root in &self.roots {
            let mut path = Vec::new();
            if let Some(tree) = keep_leaves(root, &mut path, &keep) {
                filtered.roots.push(tree);
            }
        }
        filtered.handlers = self
            .handlers
            .iter()
            .filter(|(path, _)| keep(path))
            .map(|(path, handler)| (path.clone(), handler.clone()))
            .collect();
        filtered
    }

    /// The root commands' declarations, in registration order.
    pub fn declarations(&self) -> impl Iterator<Item = &Node<NativeOperation>> {
        self.roots.iter()
    }

    /// Whether `path` resolves to an enabled leaf command in the set, such as
    /// `&["jush", "file", "view"]`.
    pub fn has_leaf(&self, path: &[&str]) -> bool {
        let Some((root_name, rest)) = path.split_first() else {
            return false;
        };
        let Some(mut node) = self.roots.iter().find(|root| root.name() == *root_name) else {
            return false;
        };
        for name in rest {
            node = match node {
                Node::Group(group) => match group.subcommands.iter().find(|child| child.name() == *name) {
                    Some(child) => child,
                    None => return false,
                },
                Node::Leaf(_) => return false,
            };
        }
        matches!(node, Node::Leaf(_))
    }

    /// The model's capability index of the set's top-level groups;
    /// nothing when it has none.
    pub fn render_index(&self) -> CapabilityIndex {
        let groups = self
            .roots
            .iter()
            .flat_map(top_level_groups)
            .filter_map(|(path, group)| {
                let entry = group
                    .index_entry
                    .as_deref()
                    .expect("registration refuses a top-level group without an index entry");
                (!entry.is_empty()).then_some((path, entry, group))
            });
        render_index(groups)
    }

    /// Runs the `rpc` leaf `invocation.path` names.
    ///
    /// - The arguments arrived as JSON and are validated as they are: no text
    ///   is converted, so `"7"` for a number is a usage error.
    /// - A usage error is told in clap's shape ([`CommandSet::tell`]).
    pub async fn dispatch(&self, invocation: RpcInvocation, port: RpcPort) -> Result<u8, RpcError> {
        let path = invocation.path.clone();
        self.run(invocation, port).await.map_err(|error| self.tell(&path, error))
    }

    /// Runs the `rpc` leaf `invocation.path` names, as
    /// [`CommandSet::dispatch`] does, with a usage error's message alone,
    /// for a set whose caller's dispatcher tells it, as a plugin's own set
    /// is behind the backend's.
    pub async fn run(&self, invocation: RpcInvocation, port: RpcPort) -> Result<u8, RpcError> {
        let handler = self.check(&invocation)?.clone();
        handler.call(invocation, port).await
    }

    /// The `rpc` leaf `invocation.path` names, with its handler, once the
    /// arguments are valid against its input, as [`CommandSet::dispatch`]
    /// checks them; a usage error holds the message alone, for
    /// [`CommandSet::tell`].
    pub fn check(&self, invocation: &RpcInvocation) -> Result<&Rc<dyn RpcHandler>, RpcError> {
        let (leaf, handler) = self
            .leaf(&invocation.path)
            .zip(self.handlers.get(&invocation.path))
            .ok_or_else(|| RpcError::Failed("not an rpc command of this conversation".into()))?;
        leaf.check_input(&invocation.args).map_err(RpcError::Usage)?;
        Ok(handler)
    }

    /// The failure of a call to the `rpc` leaf `path` names as its caller
    /// reads it: a usage error's message, the check's or the handler's, in
    /// clap's shape with the leaf's usage line (`crates/command-declarations/src/parse.rs`); any other failure as it is.
    pub fn tell(&self, path: &[String], error: RpcError) -> RpcError {
        match (error, self.leaf(path)) {
            (RpcError::Usage(message), Some(leaf)) => {
                RpcError::Usage(leaf.refuse(&path.join(" "), message).to_string())
            }
            (error, _) => error,
        }
    }

    fn leaf(&self, path: &[String]) -> Option<&Leaf<NativeOperation>> {
        let (root_name, below) = path.split_first()?;
        let mut node = self.roots.iter().find(|root| root.name() == root_name)?;
        for name in below {
            let Node::Group(group) = node else {
                return None;
            };
            node = group
                .subcommands
                .iter()
                .find(|child| child.name() == name)?;
        }
        node.leaf()
    }
}

/// The top-level groups of the root `root`, with their paths: the groups of
/// the `jush` root, or the root itself when it is any other group.
fn top_level_groups(root: &Node<NativeOperation>) -> Vec<(Vec<&str>, &Group<NativeOperation>)> {
    match root {
        Node::Group(group) if group.name == JUSH_ROOT => group
            .subcommands
            .iter()
            .filter_map(|child| match child {
                Node::Group(child) => Some((vec![JUSH_ROOT, child.name.as_str()], child)),
                Node::Leaf(_) => None,
            })
            .collect(),
        Node::Group(group) => vec![(vec![group.name.as_str()], group)],
        Node::Leaf(_) => Vec::new(),
    }
}

/// Checks a declared tree: its builders' refusals, the declaration rules,
/// an index entry on each top-level group, each leaf's input against the
/// subset, and one handler for exactly each `rpc` leaf.
fn check(declared: &Declared) -> Result<(), RegisterError> {
    let name = declared.tree.name();
    if let Some(error) = &declared.error {
        return Err(RegisterError(format!("\"{name}\": {error}")));
    }
    declared
        .tree
        .validate()
        .map_err(|error| RegisterError(format!("\"{name}\": {error}")))?;
    for (path, group) in top_level_groups(&declared.tree) {
        if group.index_entry.is_none() {
            return Err(RegisterError(format!(
                "\"{}\": a top-level command group needs an index entry",
                path.join(" ")
            )));
        }
    }
    let mut rpc_leaves = Vec::new();
    let mut path = Vec::new();
    walk_leaves(&declared.tree, &mut path, &mut |path, leaf| {
        if let Some(schema) = &leaf.input {
            check_input_subset(schema)
                .map_err(|error| RegisterError(format!("\"{}\" {error}", path.join(" "))))?;
        }
        if leaf.kind == LeafKind::Rpc {
            rpc_leaves.push(path.to_vec());
        }
        Ok(())
    })?;
    for leaf in &rpc_leaves {
        if !declared.handlers.iter().any(|(path, _)| path == leaf) {
            return Err(RegisterError(format!(
                "rpc command \"{}\" has no handler",
                leaf.join(" ")
            )));
        }
    }
    for (path, _) in &declared.handlers {
        if !rpc_leaves.contains(path) {
            return Err(RegisterError(format!(
                "\"{}\" is not an rpc command, so it takes no handler",
                path.join(" ")
            )));
        }
    }
    Ok(())
}

/// The group at `path` below `node`.
fn group_mut<'a>(
    node: &'a mut Node<NativeOperation>,
    path: &[&str],
) -> Option<&'a mut Group<NativeOperation>> {
    let mut node = node;
    for name in path {
        node = match node {
            Node::Group(group) => group
                .subcommands
                .iter_mut()
                .find(|child| child.name() == *name)?,
            Node::Leaf(_) => return None,
        };
    }
    match node {
        Node::Group(group) => Some(group),
        Node::Leaf(_) => None,
    }
}

fn walk_leaves(
    node: &Node<NativeOperation>,
    path: &mut Vec<String>,
    visit: &mut impl FnMut(&[String], &Leaf<NativeOperation>) -> Result<(), RegisterError>,
) -> Result<(), RegisterError> {
    path.push(node.name().to_owned());
    let result = match node {
        Node::Group(group) => group
            .subcommands
            .iter()
            .try_for_each(|child| walk_leaves(child, path, visit)),
        Node::Leaf(leaf) => visit(path, leaf),
    };
    path.pop();
    result
}

fn keep_leaves(
    node: &Node<NativeOperation>,
    path: &mut Vec<String>,
    keep: &impl Fn(&[String]) -> bool,
) -> Option<Node<NativeOperation>> {
    path.push(node.name().to_owned());
    let kept = match node {
        Node::Leaf(_) => keep(path).then(|| node.clone()),
        Node::Group(group) => {
            let subcommands: Vec<_> = group
                .subcommands
                .iter()
                .filter_map(|child| keep_leaves(child, path, keep))
                .collect();
            (!subcommands.is_empty()).then(|| {
                Node::Group(Group {
                    name: group.name.clone(),
                    summary: group.summary.clone(),
                    index_entry: group.index_entry.clone(),
                    details: group.details.clone(),
                    disabled: group.disabled.clone(),
                    subcommands,
                })
            })
        }
    };
    path.pop();
    kept
}
