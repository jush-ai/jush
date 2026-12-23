//! What the plugin does for its commands and its page.

use jush_command_package_browser_protocol::browser::DrawResult;
use jush_command_protocol::{MAX_MEDIUM_BYTES, MediumFacts};
use jush_device_interface::{DeviceFile, DeviceRead, RpcInvocation, RpcPort};
use jush_plugin_interface::{CallKind, PluginError, PluginPort, Scope, SourceBlock, decode_args};
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::commands::{CreateArgs, GuideArgs, Kind, draw};
use crate::frame::{self, FrameSize};
use crate::page::{self, DEFAULT_LOOK, Libraries};
use crate::store;

const CREATE: &str = "jush widget create";

/// The width a widget's page has in a reply in the conversation's column at
/// its widest, which its screenshots are drawn at: the column, at most 50rem, 800px
/// (`packages/web-ui/src/agent/SessionSurface.vue`), less the reply's inset of
/// 2rem on each side (`--agent-pad-x`,
/// `packages/web-ui/src/styles/product-appearance.css`), less the 1px line of
/// the card the block draws around it on each side
/// (`crates/plugin-widget/page/src/WidgetBlock.vue`).
const PAGE_WIDTH: u32 = 734;

/// How long a screenshot may take, a browser that starts for it included.
const DRAW_TIMEOUT_MS: u64 = 60_000;

/// The guide `jush widget guide` prints.
const GUIDE: &str = include_str!("../guide/guide.md");

/// Runs `create`: keeps the page, prints the widget's ID and frame, and
/// shows the agent the widget light and dark.
pub(crate) async fn create(invocation: &RpcInvocation, port: &PluginPort) -> Result<u8, PluginError> {
    let args: CreateArgs = decode_args(invocation)?;
    let rpc = port.rpc();
    if !args.page.trim_start().starts_with('<') {
        rpc.stderr(format!("{CREATE}: the page is not HTML: it starts with no tag\n"))
            .await?;
        return Ok(1);
    }
    let frame = match frame::declared(&args.page) {
        Ok(frame) => frame,
        Err(why) => {
            rpc.stderr(format!("{CREATE}: {why}\n")).await?;
            return Ok(1);
        }
    };
    let widget = store::add(
        port,
        &invocation.context.conversation,
        args.page.clone(),
        page::title(&args.page),
        frame.clone(),
    )
    .await?;
    // The pages learn its frame before a reply names it.
    port.changed(Scope::User).await?;
    rpc.stdout(format!("w{}  {}\n", widget.number, frame.describe()))
        .await?;
    screenshots(port, &rpc, widget.number, &args.page, &frame).await?;
    Ok(0)
}

/// Hands the call's job the widget drawn light and dark; a device whose
/// browser cannot draw it says so on stderr instead.
async fn screenshots(
    port: &PluginPort,
    rpc: &RpcPort,
    number: u32,
    page: &str,
    frame: &FrameSize,
) -> Result<(), PluginError> {
    for theme in ["light", "dark"] {
        let mut attributes: Map<String, Value> = DEFAULT_LOOK
            .iter()
            .map(|(name, value)| ((*name).to_owned(), json!(value)))
            .collect();
        attributes.insert("data-theme".into(), json!(theme));
        let look = json!({ "attributes": attributes });
        // The reply's background, which the frame itself does not paint.
        let prelude = format!(
            "<script>window.name = {};</script><style>html:root {{ background: var(--surface); }}</style>",
            serde_json::to_string(&look.to_string()).map_err(PluginError::failed)?
        );
        let mut args = Map::new();
        args.insert("width".into(), json!(PAGE_WIDTH));
        if let Some(height) = frame.height_at(PAGE_WIDTH) {
            args.insert("height".into(), json!(height));
        }
        args.insert("timeout".into(), json!(DRAW_TIMEOUT_MS));
        let document = page::bootstrapped(page, &prelude, Libraries::Held);
        let drawn = match port.package_call_reading(draw(), args, document, CallKind::Starts).await {
            Ok(drawn) => drawn,
            Err(error) => {
                rpc.stderr(format!("{CREATE}: screenshots skipped: {error}\n"))
                    .await?;
                return Ok(());
            }
        };
        let drawn: DrawResult = serde_json::from_value(drawn)
            .map_err(|error| PluginError::failed(format!("the browser's picture cannot be read: {error}")))?;
        // Content taller than the frame grows it once the page loads, which
        // moves the reply below it; a screenshot shows only a page that ends
        // too soon.
        if theme == "light"
            && frame.height_at(PAGE_WIDTH).is_some()
            && drawn.content_height > drawn.height
        {
            let grows = match frame.max_height {
                Some(max) if max < drawn.content_height => {
                    format!("the frame grows only to its max-height of {max}px, so the rest scrolls inside it")
                }
                _ => "the frame grows to hold it once the page loads, which moves the reply below it".to_owned(),
            };
            rpc.stderr(format!(
                "{CREATE}: the page's content is {content}px tall at {PAGE_WIDTH}px wide, {over}px more than its frame's {height}px: {grows}; {what}\n",
                content = drawn.content_height,
                over = drawn.content_height - drawn.height,
                height = drawn.height,
                what = if frame.height.is_some() {
                    format!("declare at least {}px", drawn.content_height)
                } else {
                    "size the page by the frame".to_owned()
                },
            ))
            .await?;
        }
        // The browser drew the picture on the job's own device, where it is read.
        let read = port
            .read_device_files(vec![DeviceRead::content(drawn.path.clone(), MAX_MEDIUM_BYTES)])
            .await;
        let Ok(Some(DeviceFile::File { bytes, size })) = read.map(|files| files.into_iter().next()) else {
            rpc.stderr(format!("{CREATE}: screenshots skipped: the picture the browser drew cannot be read\n"))
                .await?;
            return Ok(());
        };
        if size > MAX_MEDIUM_BYTES {
            rpc.stderr(format!("{CREATE}: the {theme} screenshot is over {MAX_MEDIUM_BYTES} bytes and was left out\n"))
                .await?;
            continue;
        }
        let bytes = bytes.into_bytes();
        let facts = MediumFacts {
            media_type: "image/png".into(),
            name: Some(format!("w{number}-{theme}.png")),
            width: Some(drawn.width * 2),
            height: Some(drawn.height * 2),
            duration_ms: None,
        };
        rpc.medium(facts, bytes).await?;
    }
    Ok(())
}

/// Runs `guide`: the guide, or the page of the kind it names.
pub(crate) async fn guide(invocation: &RpcInvocation, port: &PluginPort) -> Result<u8, PluginError> {
    let args: GuideArgs = decode_args(invocation)?;
    let text = match args.kind {
        None => GUIDE,
        Some(Kind::Line) => include_str!("../guide/kinds/line.html"),
        Some(Kind::Bar) => include_str!("../guide/kinds/bar.html"),
        Some(Kind::Scatter) => include_str!("../guide/kinds/scatter.html"),
        Some(Kind::Heatmap) => include_str!("../guide/kinds/heatmap.html"),
        Some(Kind::Share) => include_str!("../guide/kinds/share.html"),
        Some(Kind::Table) => include_str!("../guide/kinds/table.html"),
        Some(Kind::Flow) => include_str!("../guide/kinds/flow.html"),
    };
    port.rpc().stdout(text).await?;
    Ok(0)
}

/// A widget's facts, which a reply's data carries for its block: its frame
/// and its page's title, none for a page without one.
#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WidgetFacts {
    pub(crate) frame: FrameSize,
    pub(crate) title: Option<String>,
}

/// The facts of the widgets `ids`, null for one the user does not have, or
/// whose value cannot be read: one such widget leaves the others' facts.
pub(crate) async fn facts(ids: Vec<String>, port: &PluginPort) -> Result<Map<String, Value>, PluginError> {
    let mut facts = Map::new();
    for id in ids {
        let widget = store::read_facts(port, &id).await.ok().flatten().map(|widget| WidgetFacts {
            frame: widget.frame,
            title: widget.title,
        });
        facts.insert(id, serde_json::to_value(widget).map_err(PluginError::failed)?);
    }
    Ok(facts)
}

/// The widget `id`'s page with its bootstrap, which the backend serves for
/// the block's frame; none for a widget the user does not have. For a
/// program's page of `conversation`, none for another conversation's widget,
/// whose number anyone can guess, and its libraries in itself.
pub(crate) async fn document(id: &str, conversation: Option<&str>, port: &PluginPort) -> Result<Option<String>, PluginError> {
    let Some((widget, page)) = store::read(port, id).await? else {
        return Ok(None);
    };
    let libraries = match conversation {
        None => Libraries::Served,
        Some(conversation) if widget.conversations.iter().any(|owner| owner == conversation) => Libraries::Held,
        Some(_) => return Ok(None),
    };
    Ok(Some(page::bootstrapped(&page, "", libraries)))
}

/// The widget a Markdown document's `jush-widget` block holds, `page`, the
/// page `jush widget create` takes: its facts and its document, as a kept
/// widget's would be; none for a page `create` would refuse, which the
/// document shows as its code.
pub(crate) fn source_block(page: &str) -> Result<Option<SourceBlock>, PluginError> {
    if !page.trim_start().starts_with('<') {
        return Ok(None);
    }
    let Ok(frame) = frame::declared(page) else {
        return Ok(None);
    };
    let facts = WidgetFacts { frame, title: page::title(page) };
    Ok(Some(SourceBlock {
        facts: serde_json::to_value(facts).map_err(PluginError::failed)?,
        document: page::bootstrapped(page, "", Libraries::Served),
    }))
}

/// The guide's pages the gallery's replies and documents show, as the reply
/// draws them, and each page as a document's `jush-widget` block holds it,
/// by the IDs the gallery gives them
/// (`packages/web-gallery/src/fixtures/widgets.ts`).
pub fn specimens() -> Vec<(String, Value)> {
    [
        include_str!("../guide/kinds/line.html"),
        include_str!("../guide/kinds/heatmap.html"),
        include_str!("../guide/kinds/flow.html"),
    ]
    .iter()
    .enumerate()
    .map(|(index, kind)| {
        let number = index as u32 + 1;
        let specimen = serde_json::json!({
            "frame": frame::declared(kind).expect("a guide's page declares a frame that reads"),
            "title": page::title(kind),
            "document": page::bootstrapped(kind, "", Libraries::Served),
            "page": kind,
        });
        (format!("w{number}"), specimen)
    })
    .collect()
}
