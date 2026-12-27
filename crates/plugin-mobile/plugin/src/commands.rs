//! The `jush mobile` group (`crates/plugin-mobile/command/src/operations.rs`): one leaf per
//! operation of the `jush.mobile` package, its arguments and `--json` result
//! declared from the `command-package-mobile-protocol` types, so the command
//! line, the runner's check and the operation read one definition.

use jush_command_declarations::NativeOperation;
use jush_command_package_mobile_protocol::PACKAGE;
use jush_command_package_mobile_protocol::mobile::*;
use jush_device_interface::{GroupBuilder, LeafBuilder};

/// The group's summary.
const SUMMARY: &str = "Operate the simulators of the device running this shell, and the Android phones its adb reaches, as a person would, while the user watches and operates them in their window. Every coordinate is a pixel of the simulator's screenshot. Element references come from inspect.";
/// The group's entry in the model's capability index.
const ENTRY: &str = "iOS simulators, Android emulators and Android phones over adb, their virtual displays too: pair or connect a phone, open, screenshot, UI tree, tap, swipe, type, rotate, record, install and launch apps, logs, erase.";

const SUCCESS: &str = "a short readable result; one validated JSON value with --json";
const FAILURE: &str = "a mobile error on stderr with nonzero exit status; an input is never replayed automatically";

/// Declares each operation's leaf from its name, its input and result types,
/// the fields its command line gives in order, and its summary.
macro_rules! operations {
    ($($name:literal => $input:ty, $result:ty, $summary:expr;)*) => {
        /// Every operation's leaf, in the package's order.
        fn leaves() -> Vec<LeafBuilder> {
            vec![$(leaf::<$input, $result>($name, positionals($name), $summary),)*]
        }

        /// The operation each leaf of the group runs, by the leaf's name.
        pub fn leaf_operations() -> Vec<(&'static str, NativeOperation)> {
            vec![$(($name, operation($name)),)*]
        }
    };
}

operations! {
    "list" => ListInput, ListResult, "List this device's simulators and the Android phones adb reaches: the simctl id, AVD name or adb serial open takes, platform, system, state, the handle while open here, model and name; why a platform has none is a warning on stderr.";
    "open" => OpenInput, OpenResult, format!("Open a simulator by its name or simctl id, booting it without a window when it is shut down, or an Android phone by its name or adb serial, such as 192.0.2.10:5555; prints its handle, such as m1, its screenshot size and its native id, and shows it in the user's Simulators window. --virtual opens a new virtual display of the phone instead, a device of its own that leaves the phone's screen as it is: several run side by side, each with its own app, and closing one ends what runs on it. Name each after what it is for with --name, which the user reads in that window. --app launches an app on what it opened: open 192.0.2.10:5555 --virtual --name Checkout --app com.example.app. While the user has human input on in their settings, taps, swipes and typing, those of a program on the device's surface such as Skydive included, take a person's time and ways: a tap lands around an element's middle, and text goes in at about 55 words a minute; open then prints the seed they are drawn from, and --seed with the same actions repeats them.");
    "close" => CloseInput, CloseResult, "Close a device; shuts it down when jush mobile booted it, else leaves it booted. A virtual display goes with what runs on it.";
    "screenshot" => ScreenshotInput, ScreenshotResult, format!("Capture the settled screen: its PNG's bytes on stdout, its long side at most {SCREENSHOT_LONG_SIDE} pixels, so jush mobile screenshot m1 | jush file view shows it to you and > shot.png saves it; or save a new PNG with --output. Waits up to 1.5 s for the screen to stop changing.");
    "inspect" => InspectInput, InspectResult, "Read the settled screen's UI tree, alerts and the keyboard included: each element's ref, role, label, value, identifier, frame in screenshot pixels and state.";
    "tap" => TapInput, TapResult, "Tap an element, or x y in screenshot pixels: tap m1 text=Continue, tap m1 id=submit, tap m1 e7 (a ref from the last inspect), tap m1 540 1210. text= and id= need no inspect and wait until the element is there, 10 s by default. Returns once the device took the tap; wait waits for what the tap changes.";
    "swipe" => SwipeInput, SwipeResult, "Swipe from x1 y1 to x2 y2 in screenshot pixels, or across an element so its content moves up, down, left or right: swipe m1 id=list up.";
    "type" => TypeInput, TypeResult, "Type text into the focused field, or tap --into <element> first, such as --into id=email or --into text=Email, checking that it landed and saying what the field holds, or, when the screen's tree names no focused field, as a field an app hides behind boxes it draws, sending the keys unchecked; --replace sets the field's text at once instead of adding to it.";
    "key" => KeyInput, KeyResult, "Press home, lock, volume-up or volume-down, or the keyboard's enter, delete, tab or escape.";
    "rotate" => RotateInput, RotateResult, "Turn the device portrait or landscape, or a quarter turn left or right; screenshots and coordinates follow it.";
    "fold" => FoldInput, FoldResult, "Fold or open a foldable: closed, half-open or open, or the hinge's angle from 0 (closed) to 180 (flat) on iPhone Duo; closed or open on an Android foldable. Screenshots and coordinates follow the display that is lit, and refs from an earlier inspect no longer hold.";
    "appearance" => AppearanceInput, AppearanceResult, "Switch the system to light or dark, or toggle it.";
    "wait" => WaitInput, WaitResult, "Wait until an element shows --text, an element appears (--element) or is gone (--gone), such as --gone text=Loading, re-reading the tree; 30 s by default.";
    "record" => RecordInput, RecordResult, record_about("device", "m1");
    "surface" => SurfaceInput, SurfaceResult, "Print the address that offers a device to a command that operates screens, such as jush skydive run --surface; it stays the same while the device stays connected. The operator has a mouse and a keyboard there, and has to be told what they do, such as by --context. On both platforms a click is a tap, with any button; the left button held for a second is a long press; a drag with the left button and the wheel swipe; text goes into the focused field, where cmd+a and the other shortcuts for text work, and no others do; a drag from the bottom edge to the middle goes home, which the key home does not. On iOS an app goes back by its own button or a drag from the left edge, and a drag down from the middle of the Home Screen opens Search; on Android escape goes back, and a drag up from the middle of the home screen shows all apps.";
    "install" => InstallInput, InstallResult, "Install an app's build, an .apk on an Android emulator or phone or an .app on an iOS simulator, replacing an installed version and keeping its data; prints the app's id, which launch and logs take.";
    "launch" => LaunchInput, LaunchResult, "Bring an installed app in front by its id, starting it when it is not running, as a tap on its icon does; on a phone with virtual displays it comes to this one from wherever it runs. --restart stops it first, so it starts from the beginning.";
    "logs" => LogsInput, LogsResult, format!("Read the device's log, followed since it opened, without clearing it: the last entries, or those after --after <cursor>, the cursor the last read printed; --app keeps one app's entries across its restarts, --filter those holding a text, --level those at a level or above. An iOS app's own debug messages and what it prints are there when launch started it. The last {} MB are kept.", LOG_BYTES / (1024 * 1024));
    "erase" => EraseInput, EraseResult, "Erase the device to its factory state, every app and its data, the settings and the device's identifiers, and start it again under the same handle; takes about a minute. Not for a phone.";
    "connect" => ConnectInput, ConnectedPhone, "Connect an Android phone on this device's network by its IP address and port, as its Wireless debugging screen shows them; port 5555 without one. A phone this device was never paired with is paired first, with pair.";
    "pair" => PairInput, PairResult, "Pair with an Android phone and connect it: pair 192.0.2.10:37123 482915. Ask the user for the two: the address and six digits their phone shows in Settings, Developer options, Wireless debugging, Pair device with pairing code; the code expires as they close it. The phone and this device must share a network, so run it on the user's device that does.";
    "disconnect" => DisconnectInput, DisconnectResult, "End adb's connection to a phone over the network, by its adb serial; what is open on it closes. It stays paired.";
}

fn operation(name: &str) -> NativeOperation {
    NativeOperation {
        package: PACKAGE.into(),
        operation: format!("{PREFIX}{name}"),
    }
}

/// The `mobile` group.
pub(crate) fn mobile_group() -> GroupBuilder {
    leaves().into_iter().fold(
        GroupBuilder::new("mobile", SUMMARY).index_entry(ENTRY),
        GroupBuilder::leaf,
    )
}

fn leaf<I: schemars::JsonSchema, R: schemars::JsonSchema>(
    name: &'static str,
    positionals: &[&'static str],
    summary: impl Into<String>,
) -> LeafBuilder {
    LeafBuilder::native(name, summary, operation(name))
        .input::<I>()
        .positionals(positionals.iter().copied())
        .json_output::<R>()
        .success_output(match name {
            "screenshot" => {
                "the PNG's bytes on stdout and what it captured on stderr, so pipe it into jush file view to see it or redirect it to save it; with --output, the file saved; --json requires --output"
            }
            "record" => "start and stop: the recording's ID and state; frames: the changed frames as a table; note: the time it shows from; export: one image path per line, or with --sheet the sheet's path, or with --mp4 the video's bytes on stdout, or with --output the file saved",
            _ => SUCCESS,
        })
        .failure_output(FAILURE)
}
