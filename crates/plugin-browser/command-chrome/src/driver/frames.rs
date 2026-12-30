//! One frame inventory joins in-process documents and attached renderer sessions.
use std::collections::{HashMap, HashSet};

use chromiumoxide::{
    Page,
    cdp::browser_protocol::{
        accessibility::{AxNode, GetFullAxTreeParams},
        dom::{GetDocumentParams, Node},
        page::{Frame, FrameId, GetFrameTreeParams},
        target::{EventAttachedToTarget, EventDetachedFromTarget, TargetId},
    },
};
use futures_util::StreamExt;

use crate::driver::operation::{BrowserError, Result};

pub struct Document {
    pub frame: Frame,
    pub page: Page,
    pub parent_page: Option<Page>,
}

pub struct Snapshot {
    pub main: FrameId,
    pub frames: Vec<Document>,
    pub documents: HashMap<TargetId, (Node, FrameId)>,
}

/// A child session can disappear after the frame inventory, while a locator
/// is still reading it. Only the live tab can confirm that it went away.
pub(crate) async fn read<T>(
    tab: &Page,
    renderer: &Page,
    work: impl Future<Output = Result<T>>,
) -> Result<T> {
    let result = work.await;
    if matches!(
        result,
        Err(BrowserError::Connection(_) | BrowserError::TabNotFound)
    ) && renderer.session_id() != tab.session_id()
        && tab
            .related_page(renderer.target_id().clone())
            .await?
            .is_none_or(|current| current.session_id() != renderer.session_id())
    {
        return Err(BrowserError::StaleReference);
    }
    result
}

/// Capture browser frame documents through each renderer that owns their DOM.
pub async fn capture(page: &Page) -> Result<Snapshot> {
    inventory(page, None).await
}

async fn tree(renderer: &Page) -> Result<Vec<Frame>> {
    let tree = renderer.execute(GetFrameTreeParams {}).await?.result.frame_tree;
    let mut pending = vec![tree];
    let mut frames = Vec::new();
    while let Some(tree) = pending.pop() {
        frames.push(tree.frame);
        pending.extend(tree.child_frames.unwrap_or_default().into_iter().rev());
    }
    Ok(frames)
}

async fn document(renderer: &Page) -> Result<Node> {
    Ok(renderer
        .execute(GetDocumentParams::builder().depth(-1).pierce(true).build())
        .await?
        .result
        .root)
}

/// A frame with an inaccessible accessibility tree still contributes its DOM.
pub(crate) type Trees = HashMap<FrameId, std::result::Result<Vec<AxNode>, String>>;

/// Keep the reads of a renderer's documents together. Waiting for the parent
/// to decode before asking for a child can miss every document of a frame
/// that refreshes often. The last frame tree brackets the reads in Chrome,
/// not the work of decoding and joining their answers here.
async fn observe(renderer: &Page, frames: &[Frame], trees: &mut Trees) -> Result<Node> {
    // A frame tree omits other renderers. One target event or lag during
    // this read invalidates the join. Don't wait for unrelated renderers
    // to finish before checking it.
    let mut added = renderer.event_listener_with_capacity::<EventAttachedToTarget>(1).await?;
    let mut removed = renderer.event_listener_with_capacity::<EventDetachedFromTarget>(1).await?;
    let requests = frames.iter().rev().map(|frame| {
        renderer.execute(GetFullAxTreeParams::builder().frame_id(frame.id.clone()).build())
    });
    // Chrome can drop an outstanding reply with a destroyed renderer.
    // Its subscriptions end then, even if the command is still pending.
    let batch = async {
        tokio::join!(
            biased;
            document(renderer),
            futures_util::future::join_all(requests),
            tree(renderer),
        )
    };
    let (root, answers, after) = tokio::select! {
        biased;
        _ = added.next() => return Err(BrowserError::StaleReference),
        _ = removed.next() => return Err(BrowserError::StaleReference),
        reads = batch => reads,
    };
    let root = root?;
    let after = after?;
    if frames.len() != after.len()
        || frames.iter().zip(after).any(|(a, b)| {
            a.id != b.id || a.loader_id != b.loader_id || a.parent_id != b.parent_id
        })
    {
        return Err(BrowserError::StaleReference);
    }
    for (frame, answer) in frames.iter().rev().zip(answers) {
        let nodes = match answer.map_err(BrowserError::from) {
            Ok(result) => Ok(result.result.nodes),
            Err(BrowserError::Cdp(chromiumoxide::error::CdpError::Chrome(error))) => {
                Err(error.to_string())
            }
            Err(error) => return Err(error),
        };
        trees.insert(frame.id.clone(), nodes);
    }
    Ok(root)
}

/// A retry reads new renderers before the ones that succeeded. Otherwise a
/// large, stable sibling can outlive every instance of a short-lived frame
/// before we get to it. Remember the order, never reuse an old document.
#[derive(Default)]
pub(crate) struct Sampling {
    completed: HashSet<TargetId>,
}

impl Sampling {
    pub(crate) async fn sample(&mut self, page: &Page) -> Result<(Snapshot, Trees)> {
        let mut trees = Trees::new();
        let snapshot = inventory(page, Some((self, &mut trees))).await?;
        Ok((snapshot, trees))
    }
}

/// Asset and download inventories need no accessibility trees.
async fn inventory(page: &Page, mut ax: Option<(&mut Sampling, &mut Trees)>) -> Result<Snapshot> {
    let mut pending = vec![(page.clone(), None)];
    let mut frames = Vec::new();
    let mut documents = HashMap::new();
    let mut captured = HashSet::new();
    while let Some((owner, parent_page)) = pending.pop() {
        let (local, root) = read(page, &owner, async {
            let local = tree(&owner).await?;
            let root = match &mut ax {
                Some((sampling, trees)) => {
                    let root = observe(&owner, &local, trees).await?;
                    sampling.completed.insert(owner.target_id().clone());
                    root
                }
                None => document(&owner).await?,
            };
            Ok((local, root))
        })
        .await?;
        let first = local[0].id.clone();
        for frame in local {
            captured.insert(frame.id.clone());
            frames.push(Document {
                parent_page: if frame.id == first {
                    parent_page.clone()
                } else {
                    Some(owner.clone())
                },
                frame,
                page: owner.clone(),
            });
        }
        // Page.getFrameTree omits OOPIF children. Their embedding elements
        // name the attached sessions and each child's actual parent.
        let siblings = pending.len();
        let mut nodes = vec![&root];
        while let Some(node) = nodes.pop() {
            if let Some(content) = &node.content_document {
                nodes.push(content);
            } else if let Some(id) = &node.frame_id
                && captured.insert(id.clone())
                && let Some(child) = page.related_page(TargetId::new(id.as_ref())).await?
            {
                pending.push((child, Some(owner.clone())));
            }
            nodes.extend(node.children.iter().flatten().chain(node.shadow_roots.iter().flatten()));
        }
        if let Some((sampling, _)) = &ax {
            pending[siblings..].sort_by_key(|(child, _)| {
                !sampling.completed.contains(child.target_id())
            });
        }
        documents.insert(owner.target_id().clone(), (root, first));
    }
    Ok(Snapshot {
        main: frames[0].frame.id.clone(),
        frames,
        documents,
    })
}
