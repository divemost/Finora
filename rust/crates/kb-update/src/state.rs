//! What the updater decides from facts it is given: the note about an update that is being installed (`pending.json`) after a
//! restart, the messages for an update that did not go in, and waiting for the Windows helper to say it has started.
use crate::release::newer;
use serde_json::Value;
use std::time::Duration;

/// The helper's own verdicts: `ok`, `reboot`, `cancelled`, `busy`, `blocked`, `failed`, `not_closed`, `checksum`.
const OUTCOMES: [&str; 8] = ["ok", "reboot", "cancelled", "busy", "blocked", "failed", "not_closed", "checksum"];

/// `msiOutcomeMessage`: the message for an update that didn't go in (shown after Kasboek opens again).
pub fn msi_outcome_message(outcome: &str, version: &str) -> String {
    let retry = "Try again, or install it from the release page.";
    match outcome {
        "cancelled" => format!("The update to {version} was cancelled. {retry}"),
        "busy" => format!("Another installation was running, so the update to {version} didn’t install. Try again when it has finished."),
        "blocked" => format!(
            "Windows doesn’t allow this computer to install the update to {version} (a policy blocks it). Ask whoever manages this computer."
        ),
        "not_closed" => format!("Kasboek didn’t close in time, so the update to {version} was not installed and Kasboek was opened again. {retry}"),
        "checksum" => format!("The update file for {version} didn’t match its checksum, so it was not installed. {retry}"),
        "reboot" => format!("The update to {version} needs Windows to restart before it is complete."),
        _ => format!("The update to {version} didn’t install. {retry}"),
    }
}

/// `failedUpdateMessage`: after a restart, `None` when the pending update went in (the version is the truth), else why it
/// didn't. `result` is the helper's result.json, if any.
pub fn failed_update_message(pending_version: &str, current: &str, result: Option<&Value>) -> Option<String> {
    if !newer(pending_version, current) {
        return None;
    }
    let outcome = result.and_then(|r| r.get("outcome")).and_then(Value::as_str).filter(|o| OUTCOMES.contains(o)).unwrap_or("failed");
    Some(msi_outcome_message(outcome, pending_version))
}

/// How long a note about an update that is being installed counts as recent: Windows Installer may still be busy.
pub const PENDING_GRACE_MS: i64 = 5 * 60 * 1000;

/// Milliseconds since the epoch of `2026-11-14T10:00:00Z` or `2026-11-14T10:00:00.123Z` (what `toISOString` writes); `None`
/// for anything else.
pub fn parse_iso_ms(text: &str) -> Option<i64> {
    let b = text.as_bytes();
    let num = |from: usize, to: usize| -> Option<i64> {
        let part = text.get(from..to)?;
        part.bytes().all(|c| c.is_ascii_digit()).then(|| part.parse().ok()).flatten()
    };
    let fixed = b.len() >= 20 && b[4] == b'-' && b[7] == b'-' && b[10] == b'T' && b[13] == b':' && b[16] == b':' && b[b.len() - 1] == b'Z';
    if !fixed {
        return None;
    }
    let millis = match b.len() {
        20 => 0,
        24 if b[19] == b'.' => num(20, 23)?,
        _ => return None,
    };
    let (y, m, d, h, mi, s) = (num(0, 4)?, num(5, 7)?, num(8, 10)?, num(11, 13)?, num(14, 16)?, num(17, 19)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 59 {
        return None;
    }
    // Days from civil (Howard Hinnant).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 24 + h) * 60 + mi) * 60_000 + s * 1000 + millis)
}

/// What a restart finds of an update that was started before.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pending {
    /// Probably still being installed: say nothing and touch nothing, the next start decides.
    StillRunning,
    /// It did not go in: tell the person, and drop the note.
    Failed(String),
    /// It went in, or the note says nothing usable: clean up the updates folder.
    Clean,
}

/// `afterRestart` without the files: `pending` is the note (`pending.json`), `result` the helper's result.json, if any. The
/// update may still be running when it isn't the running version yet, the helper has written no result, and the note is
/// younger than five minutes (Kasboek was started by hand after the old process ended but before the installer finished).
pub fn judge_pending(pending: &Value, result: Option<&Value>, current: &str, now_ms: i64) -> Pending {
    let Some(version) = pending.get("version").and_then(Value::as_str) else { return Pending::Clean };
    if newer(version, current) && result.is_none() {
        let age = pending.get("at").and_then(Value::as_str).and_then(parse_iso_ms).map(|at| now_ms - at);
        if age.is_some_and(|a| (0..PENDING_GRACE_MS).contains(&a)) {
            return Pending::StillRunning;
        }
    }
    match failed_update_message(version, current, result) {
        Some(message) => Pending::Failed(message),
        None => Pending::Clean,
    }
}

/// The update helper writes `started` once its plan is checked; Kasboek only quits after seeing it.
pub const HELPER_START_LIMIT: Duration = Duration::from_millis(8000);
pub const HELPER_START_POLL: Duration = Duration::from_millis(100);

pub trait HelperProbe {
    /// The `started` file exists.
    fn started(&mut self) -> bool;
    /// The helper process has ended (or could not be started).
    fn exited(&mut self) -> bool;
    fn sleep(&mut self, how_long: Duration);
    /// Time since any fixed moment.
    fn now(&mut self) -> Duration;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelperStart {
    Started,
    /// The helper ended first.
    Exited,
    Timeout,
}

/// `waitForHelperStart`: `Started` wins when both are true.
pub fn wait_for_helper_start(probe: &mut dyn HelperProbe, limit: Duration, poll: Duration) -> HelperStart {
    let begin = probe.now();
    loop {
        if probe.started() {
            return HelperStart::Started;
        }
        if probe.exited() {
            return HelperStart::Exited;
        }
        if probe.now().saturating_sub(begin) >= limit {
            return HelperStart::Timeout;
        }
        probe.sleep(poll);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn iso_times_are_read_as_to_iso_string_writes_them() {
        assert_eq!(parse_iso_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso_ms("2026-11-14T10:00:00.250Z"), Some(1_794_650_400_250));
        assert_eq!(parse_iso_ms("2026-11-14T10:00:00Z"), Some(1_794_650_400_000));
        assert_eq!(parse_iso_ms("2024-02-29T23:59:59Z"), Some(1_709_251_199_000));
        for bad in [
            "",
            "yesterday",
            "2026-11-14",
            "2026-13-14T10:00:00Z",
            "2026-11-14T10:00:00+01:00",
            "2026-11-14T10:00:00.5Z",
            "2026-11-14 10:00:00Z",
        ] {
            assert_eq!(parse_iso_ms(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_pending_update_is_judged_by_version_result_and_age() {
        let now = parse_iso_ms("2026-11-14T10:10:00.000Z").unwrap();
        let note = |at: &str| json!({ "version": "0.31.0", "at": at });
        // Went in: the running version is the pending one (or newer).
        assert_eq!(judge_pending(&note("2026-11-14T09:00:00.000Z"), None, "0.31.0", now), Pending::Clean);
        assert_eq!(judge_pending(&note("2026-11-14T09:00:00.000Z"), None, "0.32.0", now), Pending::Clean);
        // Young note, no result: probably still installing.
        assert_eq!(judge_pending(&note("2026-11-14T10:07:00.000Z"), None, "0.30.0", now), Pending::StillRunning);
        // Old note, no result: it failed without saying why.
        assert_eq!(
            judge_pending(&note("2026-11-14T10:00:00.000Z"), None, "0.30.0", now),
            Pending::Failed("The update to 0.31.0 didn’t install. Try again, or install it from the release page.".into())
        );
        // A result is the helper's verdict, whatever the age.
        let busy = json!({ "outcome": "busy" });
        assert!(
            matches!(judge_pending(&note("2026-11-14T10:09:00.000Z"), Some(&busy), "0.30.0", now), Pending::Failed(m) if m.contains("Another installation"))
        );
        let odd = json!({ "outcome": "nonsense" });
        assert!(
            matches!(judge_pending(&note("2026-11-14T09:00:00.000Z"), Some(&odd), "0.30.0", now), Pending::Failed(m) if m.contains("didn’t install"))
        );
        // A note from the future or without a usable time is not "recent".
        assert!(matches!(judge_pending(&note("2026-11-14T11:00:00.000Z"), None, "0.30.0", now), Pending::Failed(_)));
        assert!(matches!(judge_pending(&json!({ "version": "0.31.0" }), None, "0.30.0", now), Pending::Failed(_)));
        assert_eq!(judge_pending(&json!({ "nope": 1 }), None, "0.30.0", now), Pending::Clean);
    }

    #[test]
    fn every_outcome_has_its_own_message() {
        for o in ["cancelled", "busy", "blocked", "not_closed", "checksum", "reboot", "failed"] {
            assert!(msi_outcome_message(o, "1.2.3").contains("1.2.3"), "{o}");
        }
        assert_eq!(failed_update_message("1.0.0", "1.0.0", None), None);
        assert!(msi_outcome_message("cancelled", "1").contains("cancelled"));
    }

    struct Fake {
        now: Duration,
        started_at: Option<Duration>,
        exited_at: Option<Duration>,
    }

    impl HelperProbe for Fake {
        fn started(&mut self) -> bool {
            self.started_at.is_some_and(|t| self.now >= t)
        }
        fn exited(&mut self) -> bool {
            self.exited_at.is_some_and(|t| self.now >= t)
        }
        fn sleep(&mut self, how_long: Duration) {
            self.now += how_long;
        }
        fn now(&mut self) -> Duration {
            self.now
        }
    }

    #[test]
    fn waiting_for_the_helper_ends_with_started_exited_or_timeout() {
        let ms = Duration::from_millis;
        let run = |started_at, exited_at| {
            wait_for_helper_start(&mut Fake { now: ms(0), started_at, exited_at }, HELPER_START_LIMIT, HELPER_START_POLL)
        };
        assert_eq!(run(Some(ms(300)), None), HelperStart::Started);
        assert_eq!(run(None, Some(ms(300))), HelperStart::Exited);
        assert_eq!(run(Some(ms(300)), Some(ms(300))), HelperStart::Started);
        assert_eq!(run(None, None), HelperStart::Timeout);
        assert_eq!(run(Some(ms(9000)), None), HelperStart::Timeout);
    }
}
