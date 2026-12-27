//! The commands' default text: short, and Skydive's words as it wrote them.

use std::fmt::Write as _;

use jush_command_package_skydive_protocol::skydive::{Speaker, Task, TaskLine, TaskState};

use crate::error::SkydiveError;

/// How long a task's last connection ran.
pub fn lasted(task: &Task) -> String {
    let ended = task.ended_at.unwrap_or(task.started_at);
    let seconds = ended.saturating_sub(task.started_at).div_ceil(1000);
    match (seconds / 60, seconds % 60) {
        (0, seconds) => format!("{seconds} s"),
        (minutes, seconds) => format!("{minutes} min {seconds} s"),
    }
}

pub fn started(task: &Task, again: bool) -> String {
    let id = task.id.as_str();
    let surface = &task.surface;
    let started =
        if again { format!("{id} goes on, on {surface}.\n") } else { format!("{id} started on {surface}.\n") };
    started + &log(task)
}

fn log(task: &Task) -> String {
    task.log.as_ref().map(|path| format!("All it is sent and says, as JSON lines: {path}\n")).unwrap_or_default()
}

/// One text of a task, as its reader, the agent, knows who wrote it.
pub fn line(line: &TaskLine) -> String {
    let by = match line.by {
        Speaker::Agent => "You",
        Speaker::User => "The user",
        Speaker::Skydive => "Skydive",
    };
    format!("{by}: {}\n", line.text)
}

/// A task that stopped; `silent` when Skydive wrote nothing meanwhile. What
/// the user stopped waits for the user.
pub fn stopped(task: &Task, silent: bool) -> String {
    let id = task.id.as_str();
    if task.stopped_by == Some(Speaker::User) {
        return format!("The user stopped {id} after {}.\n{}", lasted(task), picture(task));
    }
    let mut text = format!("{id} stopped after {}", lasted(task));
    if silent {
        text.push_str(", and Skydive wrote nothing");
    }
    text.push_str(".\n");
    text.push_str(&picture(task));
    let _ = writeln!(text, "Answer or go on with jush skydive send {id} \"<text>\".");
    text
}

fn picture(task: &Task) -> String {
    task.picture.as_ref().map(|path| format!("Its last picture: {path}\n")).unwrap_or_default()
}

/// A task the user went on with in its window from its line `since`, as the
/// agent hears of it once it stopped.
pub fn went_on(task: &Task, since: usize) -> String {
    let lines = &task.lines[since..];
    let mut text = format!("The user went on with {} on {} in its window.\n", task.id.as_str(), task.surface);
    text.extend(lines.iter().map(line));
    match task.failure.clone() {
        Some(reason) => {
            let _ = writeln!(text, "{}", SkydiveError::Failed { id: task.id.clone(), after: lasted(task), reason });
        }
        None => text.push_str(&stopped(task, lines.iter().all(|line| line.by != Speaker::Skydive))),
    }
    text
}

/// A task at work took a text; `followed` by the command that runs it, unless
/// the user went on with it.
pub fn told(task: &Task, followed: bool) -> String {
    let id = task.id.as_str();
    let next = if followed {
        format!("The command that runs {id} prints what it writes.")
    } else {
        format!("The user went on with {id} in its window; its end wakes you.")
    };
    format!("Skydive works on {id} and was told. {next}\n")
}

fn state(task: &Task) -> String {
    match (task.state, &task.failure) {
        (TaskState::Working, _) => "working".to_owned(),
        (_, Some(_)) => format!("failed after {}", lasted(task)),
        _ if task.stopped_by == Some(Speaker::User) => format!("stopped by the user after {}", lasted(task)),
        _ => format!("stopped after {}", lasted(task)),
    }
}

pub fn shown(task: &Task) -> String {
    let mut text = format!("{} on {}: {}", task.id.as_str(), task.surface, state(task));
    if let Some(failure) = &task.failure {
        let _ = write!(text, ": {failure}");
    }
    text.push('\n');
    text.extend(task.lines.iter().map(line));
    text.push_str(&picture(task));
    text.push_str(&log(task));
    text
}

pub fn list(tasks: &[Task]) -> String {
    if tasks.is_empty() {
        return "No tasks.\n".to_owned();
    }
    let mut text = String::new();
    for task in tasks {
        let about = task.lines.first().and_then(|line| line.text.lines().next()).unwrap_or_default();
        let _ = writeln!(text, "{} on {}, {}: {about}", task.id.as_str(), task.surface, state(task));
    }
    text
}
