//! A `session/prompt`'s content as a message's: text is the message's, and an
//! image and an embedded resource are uploads. A resource, embedded or linked,
//! is also named in the text where the prompt holds it, by its path, which an
//! upload's name cannot hold and the model needs to find the file.

use agent_client_protocol_schema::v1::{ContentBlock, EmbeddedResourceResource, Error};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use jush_conversation_lane_protocol::ClientContent;
use jush_shared_types::MODEL_MEDIA_MAX_BYTES;

use super::{Gone, blocking, failed, invalid};
use crate::shard::Shard;
use crate::uploads::record_upload;

/// The most characters a file system takes in a name, as an upload's is
/// bounded (`crates/conversation-lane-protocol/src/client.rs`).
const NAME_CHARS: usize = 255;

impl Shard {
    /// The message's content that `prompt` makes, its files uploaded.
    pub(super) async fn acp_content(&self, prompt: Vec<ContentBlock>) -> Result<Vec<ClientContent>, Error> {
        let mut content = Vec::with_capacity(prompt.len());
        for block in prompt {
            match block {
                ContentBlock::Text(text) => content.push(ClientContent::Text { text: text.text }),
                ContentBlock::ResourceLink(link) => content.push(ClientContent::Text {
                    text: mention(&link.uri),
                }),
                ContentBlock::Image(image) => {
                    let bytes = decode(image.data).await?;
                    let name = match image.uri.as_deref().and_then(file_name) {
                        Some(name) => name,
                        None => match image.mime_type.split_once('/') {
                            Some((_, kind)) => sanitize(&format!("image.{kind}")),
                            None => "image".to_owned(),
                        },
                    };
                    content.push(self.acp_upload(name, &image.mime_type, bytes).await?);
                }
                ContentBlock::Resource(embedded) => {
                    let (uri, media_type, bytes) = match embedded.resource {
                        EmbeddedResourceResource::TextResourceContents(resource) => (
                            resource.uri,
                            resource.mime_type.unwrap_or_else(|| "text/plain".to_owned()),
                            Bytes::from(resource.text),
                        ),
                        EmbeddedResourceResource::BlobResourceContents(resource) => (
                            resource.uri,
                            resource.mime_type.unwrap_or_else(|| "application/octet-stream".to_owned()),
                            decode(resource.blob).await?,
                        ),
                        _ => return Err(invalid("The resource holds neither text nor bytes")),
                    };
                    let name = file_name(&uri).unwrap_or_else(|| "resource".to_owned());
                    content.push(ClientContent::Text { text: mention(&uri) });
                    content.push(self.acp_upload(name, &media_type, bytes).await?);
                }
                _ => return Err(invalid("A prompt takes text, images, resources and resource links")),
            }
        }
        if content.is_empty() {
            return Err(invalid("The prompt is empty"));
        }
        Ok(content)
    }

    /// Uploads `bytes` as the page uploads a file, and names the upload as a
    /// message does.
    async fn acp_upload(&self, name: String, media_type: &str, bytes: Bytes) -> Result<ClientContent, Error> {
        let max_bytes = MODEL_MEDIA_MAX_BYTES as usize;
        if bytes.is_empty() || bytes.len() > max_bytes {
            return Err(invalid(format!("A file of a prompt holds 1 to {max_bytes} bytes")));
        }
        let services = self.services();
        let blob = services.blobs.for_user(self.user()).put(bytes.clone()).await.map_err(failed)?;
        let size = bytes.len() as u64;
        let record = record_upload(services, self.user(), &name, media_type, &bytes, size, blob)
            .await
            .map_err(failed)?;
        tracing::info!(
            event = "attachment.stored",
            attachment = %record.id,
            bytes = size,
            by = "acp",
            "a file of an ACP prompt was stored"
        );
        Ok(ClientContent::Upload {
            r#ref: record.id.into_string(),
            file_name: name,
        })
    }
}

/// The bytes `data` encodes, decoded on the blocking pool: a file is long.
async fn decode(data: String) -> Result<Bytes, Error> {
    blocking(move || STANDARD.decode(data))
        .await
        .map_err(|Gone| failed("the backend is shutting down"))?
        .map(Bytes::from)
        .map_err(|_| invalid("The data is no base64"))
}

/// A resource as a message's text names it: a file by its path, any other by
/// its URI. A message's text is shown as it is written, so no Markdown.
fn mention(uri: &str) -> String {
    url::Url::parse(uri)
        .ok()
        .and_then(|uri| uri.to_file_path().ok())
        .and_then(|path| path.to_str().map(str::to_owned))
        .unwrap_or_else(|| uri.to_owned())
}

/// The name of the file `uri` names, none when it names none.
fn file_name(uri: &str) -> Option<String> {
    let parsed = url::Url::parse(uri).ok()?;
    let name = match parsed.to_file_path() {
        Ok(path) => path.file_name()?.to_str()?.to_owned(),
        Err(()) => parsed.path_segments()?.next_back()?.to_owned(),
    };
    let name = sanitize(&name);
    (!matches!(name.as_str(), "" | "." | "..")).then_some(name)
}

/// `name` as an upload may be named: with no separator or NUL, within the
/// bound of a file's name.
fn sanitize(name: &str) -> String {
    name.chars()
        .filter(|character| !matches!(character, '/' | '\\' | '\0'))
        .take(NAME_CHARS)
        .collect()
}
