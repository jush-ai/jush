//! A device's machine as `jush device list` and `jush device show` tell it:
//! a table's cells, and `show`'s lines.

use jush_plugin_interface::Machine;

/// The system with its architecture, such as `Ubuntu 24.04 x86_64`.
pub(crate) fn system_cell(machine: &Machine) -> Option<String> {
    let system = machine.system.as_deref()?;
    Some(match &machine.arch {
        Some(arch) => format!("{system} {arch}"),
        None => system.to_owned(),
    })
}

/// Such as `32 cores 7%`, or `32 cores` without usage.
pub(crate) fn cpu_cell(machine: &Machine) -> Option<String> {
    let cores = cores(machine.cores?);
    Some(match &machine.usage {
        Some(usage) => format!("{cores} {}", percent(usage.cpu_percent)),
        None => cores,
    })
}

/// Such as `21.3 of 63.8 GiB`, or `63.8 GiB` without usage.
pub(crate) fn memory_cell(machine: &Machine) -> Option<String> {
    let total = machine.memory_bytes?;
    Some(match &machine.usage {
        Some(usage) => used_of(usage.memory_used_bytes, total),
        None => bytes(total),
    })
}

/// Such as `1.2 of 1.8 TiB`, used of the volume's size, or its size
/// without usage.
pub(crate) fn disk_cell(machine: &Machine) -> Option<String> {
    let total = machine.disk_bytes?;
    Some(match machine.usage.as_ref().and_then(|usage| usage.disk_available_bytes) {
        Some(available) => used_of(total.saturating_sub(available), total),
        None => bytes(total),
    })
}

/// `show`'s `System:`, such as `Windows 11 Pro (build 26100), x86_64`.
pub(crate) fn system_line(machine: &Machine) -> Option<String> {
    let system = machine.system.as_deref()?;
    Some(match &machine.arch {
        Some(arch) => format!("{system}, {arch}"),
        None => system.to_owned(),
    })
}

/// `show`'s `CPU:`, such as `AMD Ryzen 9 7950X, 32 cores, 7% busy`.
pub(crate) fn cpu_line(machine: &Machine) -> Option<String> {
    let parts: Vec<String> = [
        machine.cpu.clone(),
        machine.cores.map(cores),
        machine.usage.as_ref().map(|usage| format!("{} busy", percent(usage.cpu_percent))),
    ]
    .into_iter()
    .flatten()
    .collect();
    (!parts.is_empty()).then(|| parts.join(", "))
}

/// `show`'s `GPU:` lines, such as `NVIDIA GeForce RTX 4090, 24.0 GiB`.
pub(crate) fn gpu_lines(machine: &Machine) -> Vec<String> {
    machine
        .gpus
        .iter()
        .map(|gpu| match gpu.memory_bytes {
            Some(memory) => format!("{}, {}", gpu.name, bytes(memory)),
            None => gpu.name.clone(),
        })
        .collect()
}

/// `show`'s `Memory:`, such as `21.3 of 63.8 GiB used`.
pub(crate) fn memory_line(machine: &Machine) -> Option<String> {
    let cell = memory_cell(machine)?;
    Some(if machine.usage.is_some() { format!("{cell} used") } else { cell })
}

/// `show`'s `Disk:`, such as `1.2 of 1.8 TiB used`.
pub(crate) fn disk_line(machine: &Machine) -> Option<String> {
    let cell = disk_cell(machine)?;
    let used = machine.usage.as_ref().is_some_and(|usage| usage.disk_available_bytes.is_some());
    Some(if used { format!("{cell} used") } else { cell })
}

/// `show`'s `Up:`, such as `3 days 4 hours`.
pub(crate) fn up_line(machine: &Machine) -> Option<String> {
    machine.usage.as_ref().map(|usage| duration(usage.up_seconds))
}

fn cores(count: u32) -> String {
    if count == 1 { "1 core".to_owned() } else { format!("{count} cores") }
}

fn percent(share: f32) -> String {
    format!("{share:.0}%")
}

const KIB: f64 = 1024.0;

/// The unit a total is told in, which an amount used of it shares: the
/// largest of GiB and TiB it fills one of, and MiB below a GiB.
fn unit(total: u64) -> (&'static str, f64) {
    let total = total as f64;
    if total >= KIB.powi(4) {
        ("TiB", KIB.powi(4))
    } else if total >= KIB.powi(3) {
        ("GiB", KIB.powi(3))
    } else {
        ("MiB", KIB.powi(2))
    }
}

/// An amount in a unit: one decimal below 100, whole above, as `21.3` and
/// `1007`, decided on the amount as rounded, so 99.97 is `100`.
fn number(amount: u64, scale: f64) -> String {
    let value = amount as f64 / scale;
    if (value * 10.0).round() < 1000.0 { format!("{value:.1}") } else { format!("{value:.0}") }
}

fn bytes(total: u64) -> String {
    let (unit, scale) = unit(total);
    format!("{} {unit}", number(total, scale))
}

fn used_of(used: u64, total: u64) -> String {
    let (unit, scale) = unit(total);
    format!("{} of {} {unit}", number(used, scale), number(total, scale))
}

/// Such as `3 days 4 hours`, `5 hours 12 minutes` or `8 minutes`.
fn duration(seconds: u64) -> String {
    let plural = |count: u64, word: &str| {
        if count == 1 { format!("1 {word}") } else { format!("{count} {word}s") }
    };
    let (days, hours, minutes) = (seconds / 86_400, seconds % 86_400 / 3600, seconds % 3600 / 60);
    if days > 0 {
        format!("{} {}", plural(days, "day"), plural(hours, "hour"))
    } else if hours > 0 {
        format!("{} {}", plural(hours, "hour"), plural(minutes, "minute"))
    } else {
        plural(minutes, "minute")
    }
}
