//! What the model reads of a session's media: the replayed blocks with what
//! the session holds for their media, once the session read the blobs of
//! those it holds nothing for.

use jush_agent_store::media::{self, ModelView};
use jush_agent_transcript::uncached_audio_blobs;
use jush_shared_types::{B64Bytes, BlobRef};

use super::{SessionShared, TurnError, cancel::TurnCancel, core::SessionCore};

/// The model's view of the replayed blocks, once the session holds what
/// [`held`] reads and has probed any uncached audio durations off the shard
/// thread.
pub(super) async fn model_view(
    s: &SessionShared,
    cancel: &TurnCancel,
) -> Result<ModelView, TurnError> {
    let view = held(s, cancel, SessionCore::model_view).await?;
    warm_audio_durations(uncached_audio_blobs(&view), cancel).await?;
    Ok(view)
}

/// Probes duration headers for any held audio recordings in `s`'s replayed
/// window that are not yet cached, off the shard thread.
pub(super) async fn warm_held_audio(
    s: &SessionShared,
    cancel: &TurnCancel,
) -> Result<(), TurnError> {
    let uncached = s.read(|core| {
        core.model_view()
            .map(|view| uncached_audio_blobs(&view))
            .unwrap_or_default()
    });
    warm_audio_durations(uncached, cancel).await
}

/// Probes `uncached` recordings off the async shard thread and populates the
/// shared content-addressed duration cache so replay and estimation stay O(1).
async fn warm_audio_durations(
    uncached: Vec<(BlobRef, String, B64Bytes)>,
    cancel: &TurnCancel,
) -> Result<(), TurnError> {
    if uncached.is_empty() {
        return Ok(());
    }
    let _ = cancel
        .guard(tokio::task::spawn_blocking(move || {
            for (blob, media_type, data) in uncached {
                let _ = jush_shared_types::audio::cached_duration_seconds(
                    &blob,
                    &media_type,
                    &data.into_bytes(),
                );
            }
        }))
        .await?;
    Ok(())
}

/// What `of` makes of the session once it holds the media `of` needs.
///
/// 1. The session lets go of the media nothing references any more.
/// 2. It reads the blobs of the media `of` names that it holds nothing for,
///    which after a restore is every one.
/// 3. Any newly loaded audio recordings are probed off-thread before `of`
///    computes estimates or views from them.
///
/// A stop ends the reads, and what they found is dropped.
///
/// Inside an action one read covers what `of` needs: only the running action
/// changes the transcript, and the action that asked is waiting here. Outside
/// an action, as when a `compact` frame asks for the usage, an action may
/// change the transcript during the read; the session then reads what is still
/// missing.
pub(super) async fn held<T>(
    s: &SessionShared,
    cancel: &TurnCancel,
    of: impl Fn(&SessionCore) -> Result<T, Vec<BlobRef>>,
) -> Result<T, TurnError> {
    s.update(SessionCore::release_media);
    loop {
        let unheld = match s.read(&of) {
            Ok(value) => return Ok(value),
            Err(unheld) => unheld,
        };
        let found = cancel.guard(media::read(s.store.blobs(), unheld)).await??;
        s.update(|core| core.media.absorb(found));
        warm_held_audio(s, cancel).await?;
    }
}
