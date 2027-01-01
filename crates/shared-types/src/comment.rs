//! A comment on rendered text: what the user selected in a text block of the
//! agent's reply, in a reply block such as a widget, or in a Markdown
//! document's preview, and what they wrote about it, waiting in the
//! conversation's draft and then sent with a message.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{BlockId, DeviceId, MAX_SAFE_INTEGER, MediaSource, UserContentBlock, is_blank};

/// What a comment stands on: rendered text the page shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
#[garde(context(()))]
pub enum CommentOn {
    /// A text block of the agent's reply.
    Reply {
        #[garde(skip)]
        block_id: BlockId,
    },
    /// A plugin's reply block inside a reply, such as a widget
    /// (`<widget id="w1" />`), named by its reply block, tag, ID and title.
    ReplyBlock {
        #[garde(skip)]
        block_id: BlockId,
        #[garde(length(min = 1, max = 64))]
        tag: String,
        #[garde(length(min = 1, max = 64))]
        id: String,
        #[garde(length(min = 1))]
        title: String,
    },
    /// The choices a text block of the agent's reply offers after a question
    /// (`<choices>`), by their place among the block's choices, from 1: the
    /// comment is the user's answer, and quotes the question.
    Choices {
        #[garde(skip)]
        block_id: BlockId,
        #[garde(range(min = 1))]
        number: u32,
    },
    /// A file of a device, by its absolute path, as Files or another
    /// device's tab previews it; `block` for a block its preview draws.
    File {
        #[garde(skip)]
        device: DeviceId,
        #[garde(length(min = 1))]
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[garde(dive)]
        block: Option<DocumentBlock>,
    },
    /// An attachment of the conversation, by its number such as `a7`, and
    /// its file's name, previewed from its stored copy; `block` for a block
    /// its preview draws.
    Attachment {
        #[garde(length(min = 1, max = 64))]
        id: String,
        #[garde(length(min = 1))]
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[garde(dive)]
        block: Option<DocumentBlock>,
    },
}

/// A block a Markdown document's preview draws from a fenced block
/// `jush-<tag>`, such as a widget: its tag, its place among the document's
/// blocks of that tag, from 1, and its title. A comment on it counts its
/// offsets in the block's own text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[garde(context(()))]
pub struct DocumentBlock {
    #[garde(length(min = 1, max = 64))]
    pub tag: String,
    #[garde(range(min = 1))]
    pub number: u32,
    #[garde(length(min = 1))]
    pub title: String,
}

/// One comment, whose content is a message's, as each stage of a message
/// holds its content: the transcript's and the queue's [`MessageComment`],
/// the frame's that sends it, and the draft's that waits.
///
/// `on`, `start` and `end` say where its marks stand: the reply's text block
/// or the document, and the selection's character offsets in its text as the
/// page renders it. `quote` is the text it quotes, which the model reads and
/// the message's bubble shows whatever became of the text.
///
/// `prefix` and `suffix` are the text just before and just after the quote
/// as the page rendered it, a few words each, empty where nothing stood
/// there. The page finds the quote again by them once the text changes, as
/// a document the agent edits does, and the model reads them around the
/// quote, so it can tell apart two places that hold the same words. A
/// comment on a picture has none.
///
/// A comment on a picture has `picture`, the picture it quotes: `start` is the
/// picture's place among the block's pictures as the page renders them, from 0,
/// `end` the next place, and `quote` the picture's alt text or name, which a
/// reader without the picture reads.
///
/// `at` is where the comment stands in the reading order of what it is on,
/// text and pictures together: a comment on words its `start`, a comment on a
/// picture the offset in the block's rendered text where the picture stands.
/// The comments on one place go in the order of `at`.
///
/// `picked` is the options an answer to choices picked, in their order; empty
/// for any other comment, and for an answer written in the user's own words.
///
/// `content` is what was written about it, text and files as a message's:
/// something, a word or a file, unless the comment picked an option.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, garde::Validate)]
#[serde(
    rename_all = "camelCase",
    deny_unknown_fields,
    bound(serialize = "Stage::Content: Serialize", deserialize = "Stage::Content: Deserialize<'de>")
)]
#[schemars(rename = "{Stage}Comment", bound = "Stage: JsonSchema, Stage::Content: JsonSchema")]
#[garde(context(()))]
pub struct Comment<Stage: CommentStage> {
    /// The page's id for the comment, unique in its draft.
    #[garde(length(min = 1, max = 64))]
    pub id: String,
    #[garde(dive)]
    pub on: CommentOn,
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub start: u64,
    #[garde(range(max = MAX_SAFE_INTEGER), custom(after_start(&self.start)))]
    pub end: u64,
    #[garde(range(max = MAX_SAFE_INTEGER))]
    pub at: u64,
    #[garde(length(min = 1))]
    pub quote: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    #[garde(skip)]
    pub prefix: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    #[garde(skip)]
    pub suffix: String,
    /// The picture a comment on a picture quotes: the blob of the user's the
    /// reply holds it as, or the URL its Markdown drew it from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(dive)]
    pub picture: Option<MediaSource>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[garde(inner(length(min = 1)), custom(picks_of(&self.on)))]
    pub picked: Vec<String>,
    #[garde(dive, custom(says_something::<Stage>(&self.picked)))]
    pub content: Stage::Content,
}

impl<Stage: CommentStage> Comment<Stage> {
    /// The comment with `content` in place of its own, as the stage `Next` of
    /// a message holds it.
    pub fn with_content<Next: CommentStage>(self, content: Next::Content) -> Comment<Next> {
        Comment {
            id: self.id,
            on: self.on,
            start: self.start,
            end: self.end,
            at: self.at,
            quote: self.quote,
            prefix: self.prefix,
            suffix: self.suffix,
            picture: self.picture,
            picked: self.picked,
            content,
        }
    }
}

/// A stage of a message, which names its comments and gives the form of
/// their content, the message's own at that stage: a marker, never a value.
pub trait CommentStage: Clone + PartialEq + Eq + std::fmt::Debug {
    type Content: CommentContent;
}

/// A message's content at one stage, which its comments' content has too.
pub trait CommentContent: garde::Validate<Context = ()> + Clone + PartialEq + Eq + std::fmt::Debug {
    /// Whether it says something: text that is not blank, or any file.
    fn says_something(&self) -> bool;
}

/// A part of a message's content held as a list: its text, or a file.
pub trait CommentPart: garde::Validate<Context = ()> + Clone + PartialEq + Eq + std::fmt::Debug {
    /// Whether the part says something: text that is not blank, or any file.
    fn says_something(&self) -> bool;
}

impl<Part: CommentPart> CommentContent for Vec<Part> {
    fn says_something(&self) -> bool {
        self.iter().any(CommentPart::says_something)
    }
}

/// The stage of a message the transcript, the queue and an edit's record
/// keep.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message;

impl CommentStage for Message {
    type Content = Vec<UserContentBlock>;
}

impl JsonSchema for Message {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Message".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!(false)
    }
}

/// A comment as the transcript, the queue and an edit's record keep it.
pub type MessageComment = Comment<Message>;

impl CommentPart for UserContentBlock {
    fn says_something(&self) -> bool {
        match self {
            Self::Text { text } => !is_blank(text),
            _ => true,
        }
    }
}

fn after_start(start: &u64) -> impl FnOnce(&u64, &()) -> garde::Result + '_ {
    move |end, _| {
        if end > start {
            Ok(())
        } else {
            Err(garde::Error::new("ends after it starts"))
        }
    }
}

fn picks_of(on: &CommentOn) -> impl FnOnce(&Vec<String>, &()) -> garde::Result + '_ {
    move |picked, _| {
        if picked.is_empty() || matches!(on, CommentOn::Choices { .. }) {
            Ok(())
        } else {
            Err(garde::Error::new("picks an option of no choices"))
        }
    }
}

fn says_something<Stage: CommentStage>(picked: &[String]) -> impl FnOnce(&Stage::Content, &()) -> garde::Result + '_ {
    move |content, _| {
        if !picked.is_empty() || content.says_something() {
            Ok(())
        } else {
            Err(garde::Error::new("holds no words, no file and no picked option"))
        }
    }
}

/// The comments as the model reads them, before the message's own content:
/// each quoted text as a Markdown quote ([`quoted`]), or each quoted picture
/// as an image the message carries, with the comment's content after it,
/// its text joined to the text around it by a blank line; none for a message
/// without comments. A run of comments on one document follows a line that
/// names it ([`CommentOn::heading`]); a comment on a reply names nothing. An
/// answer's picked options stand between the question and its content, several
/// as a list.
pub fn comments_content(comments: &[MessageComment]) -> Vec<UserContentBlock> {
    let mut content = Vec::new();
    let mut previous: Option<&CommentOn> = None;
    for comment in comments {
        if previous != Some(&comment.on)
            && let Some(heading) = comment.on.heading()
        {
            push_text(&mut content, &heading);
        }
        previous = Some(&comment.on);
        match &comment.picture {
            None => push_text(&mut content, &markdown_quote(&in_context(comment))),
            Some(source) => content.push(UserContentBlock::Image { source: source.clone() }),
        }
        match comment.picked.as_slice() {
            [] => {}
            [option] => push_text(&mut content, option),
            options => {
                let list: Vec<String> = options.iter().map(|option| format!("- {option}")).collect();
                push_text(&mut content, &list.join("\n"));
            }
        }
        for part in &comment.content {
            match part {
                UserContentBlock::Text { text } => push_text(&mut content, text),
                other => content.push(other.clone()),
            }
        }
    }
    content
}

impl CommentOn {
    /// The line that names a reply block or document before the comments on it,
    /// as the model reads it: a reply block by its title, tag and ID,
    /// `` `Weekly orders` (widget w1): ``; a file as a link to a device's file
    /// names it, `` `device:<id>/abs/path`: ``, its device named even when it
    /// is the conversation's, which a move changes and a transcript does not
    /// record, and a Windows path after a slash with forward slashes, as a
    /// `file:` URL writes it: `device:<id>/C:/Users/alex/plan.md`; an
    /// attachment by its name and number, `` `plan.md` (attachment a7): ``.
    /// A block of a document's preview goes before the document by its
    /// fence, place and title: ``The `jush-widget` block 2, `Weekly orders`,
    /// of `plan.md` (attachment a7):``. None for a reply, which the model
    /// wrote and knows.
    pub fn heading(&self) -> Option<String> {
        let (document, block) = match self {
            Self::Reply { .. } | Self::Choices { .. } => return None,
            Self::ReplyBlock { tag, id, title, .. } => return Some(format!("`{title}` ({tag} {id}):")),
            Self::File { device, path, block } => {
                if path.starts_with('/') {
                    (format!("`device:{device}{path}`"), block)
                } else {
                    (format!("`device:{device}/{}`", path.replace('\\', "/")), block)
                }
            }
            Self::Attachment { id, name, block } => (format!("`{name}` (attachment {id})"), block),
        };
        Some(match block {
            None => format!("{document}:"),
            Some(DocumentBlock { tag, number, title }) => {
                format!("The `jush-{tag}` block {number}, `{title}`, of {document}:")
            }
        })
    }
}

/// The words a comment quotes as the model reads them: in bold, among the
/// text around them, as `fix it, then **start at 1% of users** again.`; the
/// quote alone for a comment that kept no text around it.
fn in_context(comment: &MessageComment) -> String {
    let before = comment.prefix.trim_start();
    let after = comment.suffix.trim_end();
    if before.is_empty() && after.is_empty() {
        return comment.quote.clone();
    }
    format!("{before}**{}**{after}", comment.quote)
}

/// Puts `text` after the content's last text, a blank line between them, or
/// as a text of its own after a file.
fn push_text(content: &mut Vec<UserContentBlock>, text: &str) {
    match content.last_mut() {
        Some(UserContentBlock::Text { text: last }) => {
            last.push_str("\n\n");
            last.push_str(text);
        }
        _ => content.push(UserContentBlock::Text { text: text.to_owned() }),
    }
}

/// `text` as a Markdown quote, each of its lines after `> `, an empty one as
/// `>`: how the model reads the words a comment or a side question quotes.
pub fn markdown_quote(text: &str) -> String {
    let lines: Vec<String> = text
        .lines()
        .map(|line| if line.is_empty() { ">".to_owned() } else { format!("> {line}") })
        .collect();
    lines.join("\n")
}
