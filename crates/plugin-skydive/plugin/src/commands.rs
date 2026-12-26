//! The `jush skydive` group (`crates/plugin-skydive/command/src/operations.rs`):
//! one native leaf per operation the agent runs, its arguments and `--json`
//! result declared from the `command-package-skydive-protocol` types, so the
//! command line, the runner's check and the operation read one definition.

use jush_command_package_skydive_protocol::skydive::{
    ListInput, ListResult, RunInput, SendInput, ShowInput, StopInput, Task, positionals,
};
use jush_device_interface::{GroupBuilder, LeafBuilder};

use crate::page::operation;

/// The group's summary.
const SUMMARY: &str = "Hand one task on one screen to Skydive, which watches the screen as video and clicks and types within a fraction of a second, while the user watches it in its window. It sees that screen and what you tell it, nothing else.";
/// The group's entry in the model's capability index.
const ENTRY: &str = "Hands a task on a screen, a browser tab or a simulator, to a real-time operator that sees it as video and clicks and types at once; quicker than a command for each step.";

const FAILURE: &str = "a Skydive error on stderr with nonzero exit status; what Skydive did until then stays done";
/// What a command that follows a task prints.
const FOLLOWS: &str = "what Skydive writes, as it writes it, then how it stopped and its last picture's file; with --json, the task once it stopped";

/// The `skydive` group.
pub(crate) fn skydive_group() -> GroupBuilder {
    [
        leaf::<RunInput, Task>(
            "run",
            "Start a task on the screen at --surface, whose address jush browser surface or jush mobile surface prints, and follow it until Skydive stops, done or with a question: jush skydive run --surface \"$(jush browser surface t1)\" \"Order the blue mug and write its order number.\"",
            FOLLOWS,
        ),
        leaf::<SendInput, Task>(
            "send",
            "Answer a stopped task or have it go on, following it as run does; or tell a working one something, which drops what it was about to do.",
            FOLLOWS,
        ),
        leaf::<ListInput, ListResult>("list", "List this conversation's tasks on this device.", READABLE),
        leaf::<ShowInput, Task>("show", "Print a task's texts and state, and the file of its picture as it is now.", READABLE),
        leaf::<StopInput, Task>("stop", "Stop a task at once; send has it go on.", READABLE),
    ]
    .into_iter()
    .fold(GroupBuilder::new("skydive", SUMMARY).index_entry(ENTRY), GroupBuilder::leaf)
}

const READABLE: &str = "a short readable result; one validated JSON value with --json";

fn leaf<I: schemars::JsonSchema, R: schemars::JsonSchema>(
    name: &'static str,
    summary: &'static str,
    output: &'static str,
) -> LeafBuilder {
    LeafBuilder::native(name, summary, operation(name))
        .input::<I>()
        .positionals(positionals(name).iter().copied())
        .json_output::<R>()
        .success_output(output)
        .failure_output(FAILURE)
}
