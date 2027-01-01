//! The choices a conversation's replies offer after their questions
//! (`<choices>`), which the user answers by a click, and which of them no
//! message answers yet.
//!
//! What a text offers and what a message answers are listed as their blocks
//! are saved (`block_choices`, `block_answers`), so no block is read here. The
//! choices the user ignored are the one fact of their own.

use jush_shared_types::{Block, BlockId, CommentOn, TurnId};
use jush_web_api_protocol::conversations::{IgnoredChoices, UnansweredChoices};
use rusqlite::{Connection, OptionalExtension as _, Transaction, params};

use super::StorageError;
use super::columns::decode;
use super::path::{PATH_ROWS, POSITION};
use super::shares::offered_choices;

/// Lists what the block at `index` of `node` offers and answers, in place of
/// what its row listed.
pub(crate) fn list_choices(
    transaction: &Transaction<'_>,
    node: &str,
    index: i64,
    block: &Block,
) -> Result<(), rusqlite::Error> {
    transaction
        .prepare_cached("DELETE FROM block_choices WHERE node_id = ?1 AND idx = ?2")?
        .execute(params![node, index])?;
    transaction
        .prepare_cached("DELETE FROM block_answers WHERE node_id = ?1 AND idx = ?2")?
        .execute(params![node, index])?;
    let comments = match block {
        Block::Text(text) => {
            let mut offer = transaction
                .prepare_cached("INSERT INTO block_choices (node_id, idx, number) VALUES (?1, ?2, ?3)")?;
            for number in 1..=offered_choices(&text.text) {
                offer.execute(params![node, index, number])?;
            }
            return Ok(());
        }
        Block::User(message) => &message.comments,
        Block::Steer(message) => &message.comments,
        _ => return Ok(()),
    };
    let mut answer = transaction.prepare_cached(
        "INSERT OR IGNORE INTO block_answers (node_id, idx, block_id, number) VALUES (?1, ?2, ?3, ?4)",
    )?;
    for comment in comments {
        if let CommentOn::Choices { block_id, number } = &comment.on {
            answer.execute(params![node, index, block_id.as_str(), number])?;
        }
    }
    Ok(())
}

/// The choices on the root's path that no message there answers, in reading
/// order. Those of the turn `running` are left out: a later part of it may
/// still ask more, so none takes an answer before it ends.
pub fn unanswered_choices(
    connection: &Connection,
    running: Option<&TurnId>,
) -> Result<Vec<UnansweredChoices>, StorageError> {
    let root: Option<String> = connection
        .prepare_cached("SELECT id FROM nodes WHERE parent_id IS NULL")?
        .query_row([], |row| row.get(0))
        .optional()?;
    let Some(root) = root else {
        return Ok(Vec::new());
    };
    // Where the running turn starts; a turn that has written no block yet
    // leaves every block of the path to the turns before it.
    let end: Option<i64> = match running {
        Some(turn) => connection
            .prepare_cached(&format!(
                "SELECT min({POSITION}) FROM {PATH_ROWS} WHERE run.node_id = ?1 AND blocks.turn_id = ?2"
            ))?
            .query_row(params![root, turn.as_str()], |row| row.get(0))?,
        None => None,
    };
    let mut unanswered = connection.prepare_cached(&format!(
        "SELECT blocks.id, offered.number,
                EXISTS (SELECT 1 FROM ignored_choices AS ignored
                         WHERE ignored.block_id = blocks.id AND ignored.number = offered.number)
           FROM {PATH_ROWS} CROSS JOIN block_choices AS offered
             ON offered.node_id = blocks.node_id AND offered.idx = blocks.idx
          WHERE run.node_id = ?1 AND {POSITION} < ?2
            AND (blocks.id, offered.number) NOT IN (
              SELECT answer.block_id, answer.number
                FROM {PATH_ROWS} CROSS JOIN block_answers AS answer
                  ON answer.node_id = blocks.node_id AND answer.idx = blocks.idx
               WHERE run.node_id = ?1)
          ORDER BY {POSITION}, offered.number"
    ))?;
    let rows = unanswered.query_map(params![root, end.unwrap_or(i64::MAX)], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, u32>(1)?, row.get::<_, bool>(2)?))
    })?;
    rows.map(|row| {
        let (block_id, number, ignored) = row?;
        Ok(UnansweredChoices {
            block_id: decode("blocks", "id", BlockId::try_from(block_id))?,
            number,
            ignored,
        })
    })
    .collect()
}

/// Keeps that the user ignores `choices`.
pub fn ignore_choices(connection: &Connection, choices: &IgnoredChoices) -> Result<(), StorageError> {
    connection
        .prepare_cached("INSERT OR IGNORE INTO ignored_choices (block_id, number) VALUES (?1, ?2)")?
        .execute(params![choices.block_id.as_str(), choices.number])?;
    Ok(())
}
