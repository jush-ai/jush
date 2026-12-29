//! Neither old marker proves that the runner didn't receive the job.
//! Follow old jobs by ID. Never give them new permission to start.

use super::super::Migration;

pub(super) const MIGRATION: Migration = Migration::Sql(r#"
ALTER TABLE running_jobs DROP COLUMN sent;
ALTER TABLE running_jobs ADD COLUMN dispatch TEXT NOT NULL DEFAULT '{"kind":"sent"}';
"#);
