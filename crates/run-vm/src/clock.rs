//! Whether this host's time-stamp counter, from which the monitor makes the guest's, is the same on all its CPUs and keeps its rate.
use crate::Error;

/// What the kernel tells the time by at the moment.
const SOURCE: &str = "/sys/devices/system/clocksource/clocksource0/current_clocksource";

/// Refuses a host whose kernel keeps time by something else, as it does once it has found the counter wrong. Where the file
/// is missing, or the host is a virtual machine and has a clock of its hypervisor's there, KVM's own answer has to do.
pub(crate) fn check() -> Result<(), Error> {
    std::fs::read_to_string(SOURCE).map_or(Ok(()), |source| judge(source.trim()))
}

fn judge(source: &str) -> Result<(), Error> {
    if matches!(source, "tsc" | "kvm-clock") || source.starts_with("hyperv_clocksource") {
        return Ok(());
    }
    Err(refusal(&format!(
        "this PC's Linux keeps time by `{source}` and not by the CPU's time-stamp counter"
    )))
}

/// What is wrong, and what the user can look at.
pub(crate) fn refusal(found: &str) -> Error {
    Error::new(format!(
        "{found}, so time could run backwards in the guest, and macOS stops when it does: \
         the lines with `tsc` in `sudo dmesg` say why, and an update of the PC's BIOS may cure it"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_that_has_given_up_its_counter_is_refused() {
        for good in ["tsc", "kvm-clock", "hyperv_clocksource_tsc_page"] {
            assert!(judge(good).is_ok(), "{good}");
        }
        for other in ["hpet", "acpi_pm", "jiffies", "tsc-early", ""] {
            let refusal = judge(other).expect_err(other).to_string();
            assert!(refusal.contains(&format!("`{other}`")), "{refusal}");
        }
    }
}
