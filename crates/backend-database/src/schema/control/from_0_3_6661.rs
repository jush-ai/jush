//! Suggested replies are one of three quick replies, so the switch becomes
//! the choice it stood for.

use super::super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql("
UPDATE user_preferences
   SET preferences = json_set(
     json_remove(preferences, '$.suggestedReplies'),
     '$.quickReplies',
     CASE WHEN json_extract(preferences, '$.suggestedReplies') THEN 'suggested' ELSE 'off' END
   )
 WHERE json_type(preferences, '$.suggestedReplies') IN ('true', 'false');
");
