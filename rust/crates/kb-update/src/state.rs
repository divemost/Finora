//! What the updater decides from facts it is given: the note about an update that is being installed (`pending.json`) after a
//! restart, the messages for an update that did not go in, and waiting for the Windows helper to say it has started.
use crate::download::DownloadError;
use crate::release::newer;
use crate::signature::SignatureError;
use serde_json::Value;
use std::collections::BTreeMap;
use std::time::Duration;

/// The helper's own verdicts in `result.json`: `ok`, `reboot`, `cancelled`, `busy`, `blocked`, `failed`, `not_closed`, `checksum`, `timeout`
/// (Windows Installer took too long) and `no_installer` (it could not be run).
const OUTCOMES: [&str; 10] =
    ["ok", "reboot", "cancelled", "busy", "blocked", "failed", "not_closed", "checksum", "timeout", "no_installer"];

/// Why an update did not go in, after the restart: a verdict of the helper, or one Finora finds out itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    Cancelled,
    Busy,
    Blocked,
    Failed,
    NotClosed,
    Checksum,
    Reboot,
    Timeout,
    NoInstaller,
    NoResult,
    VersionUnchanged,
}

/// The verdicts whose public code the helper's window shows on its last line (the helper can't know the numbers, so the plan
/// carries them).
pub const WINDOW_OUTCOMES: [FailureKind; 8] = [
    FailureKind::Cancelled,
    FailureKind::Busy,
    FailureKind::Blocked,
    FailureKind::Failed,
    FailureKind::NotClosed,
    FailureKind::Checksum,
    FailureKind::Timeout,
    FailureKind::NoInstaller,
];

impl FailureKind {
    /// The name the helper writes as `outcome` (and the plan's `codes` are keyed by).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cancelled => "cancelled",
            Self::Busy => "busy",
            Self::Blocked => "blocked",
            Self::Failed => "failed",
            Self::NotClosed => "not_closed",
            Self::Checksum => "checksum",
            Self::Reboot => "reboot",
            Self::Timeout => "timeout",
            Self::NoInstaller => "no_installer",
            Self::NoResult => "no_result",
            Self::VersionUnchanged => "version_unchanged",
        }
    }

    fn from_outcome(outcome: &str) -> Option<Self> {
        Some(match outcome {
            "cancelled" => Self::Cancelled,
            "busy" => Self::Busy,
            "blocked" => Self::Blocked,
            "failed" => Self::Failed,
            "not_closed" => Self::NotClosed,
            "checksum" => Self::Checksum,
            "reboot" => Self::Reboot,
            "timeout" => Self::Timeout,
            "no_installer" => Self::NoInstaller,
            _ => return None,
        })
    }
}

/// The message for an update that didn't go in, in English, for the log; the person gets the text for the code.
pub fn msi_outcome_message(kind: FailureKind, version: &str) -> String {
    let retry = "Try again, or install it from the release page.";
    match kind {
        FailureKind::Cancelled => format!("The update to {version} was cancelled. {retry}"),
        FailureKind::Busy => {
            format!("Another installation was running, so the update to {version} didn’t install. Try again when it has finished.")
        }
        FailureKind::Blocked => format!(
            "Windows doesn’t allow this computer to install the update to {version} (a policy blocks it). Ask whoever manages this computer."
        ),
        FailureKind::NotClosed => {
            format!("Finora didn’t close in time, so the update to {version} was not installed and Finora was opened again. {retry}")
        }
        FailureKind::Checksum => format!("The update file for {version} didn’t match its checksum, so it was not installed. {retry}"),
        FailureKind::Reboot => format!("The update to {version} needs Windows to restart before it is complete."),
        FailureKind::Timeout => format!("Windows Installer took too long, so the update to {version} was stopped. {retry}"),
        FailureKind::NoResult => format!("The update to {version} left no result, so it probably didn’t finish. {retry}"),
        FailureKind::VersionUnchanged => {
            format!("The update to {version} said it was installed, but the old version is still running. {retry}")
        }
        FailureKind::Failed | FailureKind::NoInstaller => format!("The update to {version} didn’t install. {retry}"),
    }
}

/// An update that didn't go in, or a step of it that failed: the error code (the text is `errors.<code>` with `_` for `.`), the
/// values that text has, and the English message for the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateFailure {
    pub code: &'static str,
    pub vars: BTreeMap<String, String>,
    pub message: String,
}

/// The failure for `kind`. `exit_code` is Windows Installer's, or negative when it did not run.
pub fn update_failure(kind: FailureKind, version: &str, exit_code: i64) -> UpdateFailure {
    let code = match kind {
        FailureKind::Cancelled => "update.msi_cancelled",
        FailureKind::Busy => "update.msi_busy",
        FailureKind::Blocked => "update.msi_blocked",
        FailureKind::NotClosed => "update.not_closed",
        FailureKind::Checksum => "update.install_checksum",
        FailureKind::Reboot => "update.reboot",
        FailureKind::Timeout => "update.msi_timeout",
        FailureKind::NoResult => "update.no_result",
        FailureKind::VersionUnchanged => "update.version_unchanged",
        FailureKind::Failed | FailureKind::NoInstaller => "update.msi_failed",
    };
    let exit = if exit_code < 0 { "–".to_owned() } else { exit_code.to_string() };
    let vars = BTreeMap::from([("version".to_owned(), version.to_owned()), ("exitCode".to_owned(), exit)]);
    UpdateFailure { code, vars, message: msi_outcome_message(kind, version) }
}

fn failure(code: &'static str, vars: &[(&str, String)], message: impl Into<String>) -> UpdateFailure {
    UpdateFailure { code, vars: vars.iter().map(|(k, v)| ((*k).to_owned(), v.clone())).collect(), message: message.into() }
}

/// The look for updates could not reach GitHub, or got no usable answer.
pub fn check_failed() -> UpdateFailure {
    failure("update.check_failed", &[], "Could not reach GitHub to look for updates.")
}

/// GitHub answered the look for updates with this status.
pub fn http_failure(status: u16) -> UpdateFailure {
    failure("update.http", &[("status", status.to_string())], format!("GitHub answered {status}."))
}

/// The release's files could not be trusted. Only a release without a manifest or signature suggests downloading from the
/// releases page; the other two say it could not be verified and to try later. The English text is for the log and names
/// what was wrong; the person sees the text of the code.
pub fn signature_failure(e: &SignatureError) -> UpdateFailure {
    match e {
        SignatureError::Missing => failure(
            "update.signature_missing",
            &[],
            "The release has no signed update manifest, so Finora won’t offer it. Download it from the release page instead.",
        ),
        SignatureError::Invalid(why) => failure(
            "update.signature_invalid",
            &[],
            format!("The release’s signed update manifest could not be verified ({why}), so Finora won’t offer it. Try again later."),
        ),
        SignatureError::Mismatch(why) => failure(
            "update.signature_mismatch",
            &[],
            format!("The release’s signed update manifest does not match this release ({why}), so Finora won’t offer it. Try again later."),
        ),
    }
}

/// Why a download ended: `None` when the person stopped it.
pub fn download_failure(e: DownloadError) -> Option<UpdateFailure> {
    Some(match e {
        DownloadError::Cancelled => return None,
        DownloadError::Status(status) => {
            failure("update.download_status", &[("status", status.to_string())], format!("The download failed ({status})."))
        }
        DownloadError::Checksum => {
            failure("update.download_checksum", &[], "The downloaded file doesn’t match its checksum, so it was deleted. Try again later.")
        }
        DownloadError::Network | DownloadError::TooLarge | DownloadError::Io => {
            failure("update.download_stopped", &[], "The download stopped. Check the connection and try again.")
        }
    })
}

/// `failedUpdateMessage`: after a restart, `None` when the pending update went in (the version is the truth), else why it
/// didn't. `result` is the helper's result.json, if any: without a usable one it is `no_result`, and an install that says `ok`
/// while the old version runs is `version_unchanged`.
pub fn failed_update(pending_version: &str, current: &str, result: Option<&Value>) -> Option<UpdateFailure> {
    if !newer(pending_version, current) {
        return None;
    }
    let outcome = result.and_then(|r| r.get("outcome")).and_then(Value::as_str).filter(|o| OUTCOMES.contains(o));
    let Some(outcome) = outcome else { return Some(update_failure(FailureKind::NoResult, pending_version, -1)) };
    let exit = result.and_then(|r| r.get("code")).and_then(Value::as_i64).unwrap_or(-1);
    let kind = FailureKind::from_outcome(outcome).unwrap_or(FailureKind::VersionUnchanged);
    Some(update_failure(kind, pending_version, exit))
}

/// How long a note about an update that is being installed counts as recent: Windows Installer may still be busy. Longer than
/// the helper's own limit for the installation (12 minutes), and the same as `updateGrace` in tools/finora-mcp/launch.go, which
/// keeps Claude's bridge from starting Finora meanwhile.
pub const PENDING_GRACE_MS: i64 = 20 * 60 * 1000;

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
    Failed(UpdateFailure),
    /// It went in, or the note says nothing usable: clean up the updates folder.
    Clean,
}

/// `afterRestart` without the files: `pending` is the note (`pending.json`), `result` the helper's result.json, if any. The
/// update may still be running when it isn't the running version yet, the helper has written no result, and the note is
/// younger than [`PENDING_GRACE_MS`] (Finora was started by hand after the old process ended but before the installer finished).
pub fn judge_pending(pending: &Value, result: Option<&Value>, current: &str, now_ms: i64) -> Pending {
    let Some(version) = pending.get("version").and_then(Value::as_str) else { return Pending::Clean };
    if newer(version, current) && result.is_none() {
        let age = pending.get("at").and_then(Value::as_str).and_then(parse_iso_ms).map(|at| now_ms - at);
        if age.is_some_and(|a| (0..PENDING_GRACE_MS).contains(&a)) {
            return Pending::StillRunning;
        }
    }
    match failed_update(version, current, result) {
        Some(failure) => Pending::Failed(failure),
        None => Pending::Clean,
    }
}

/// The update helper writes `started` once its plan is checked; Finora only quits after seeing it.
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

    fn failed(p: &Pending) -> &UpdateFailure {
        match p {
            Pending::Failed(f) => f,
            other => panic!("not a failure: {other:?}"),
        }
    }

    #[test]
    fn a_pending_update_is_judged_by_version_result_and_age() {
        let now = parse_iso_ms("2026-11-14T10:10:00.000Z").unwrap();
        let note = |at: &str| json!({ "version": "0.31.0", "at": at });
        // Went in: the running version is the pending one (or newer).
        assert_eq!(judge_pending(&note("2026-11-14T09:00:00.000Z"), None, "0.31.0", now), Pending::Clean);
        assert_eq!(judge_pending(&note("2026-11-14T09:00:00.000Z"), None, "0.32.0", now), Pending::Clean);
        // Young note, no result: probably still installing (also 19 minutes in: Windows Installer may take long).
        assert_eq!(judge_pending(&note("2026-11-14T10:07:00.000Z"), None, "0.30.0", now), Pending::StillRunning);
        assert_eq!(judge_pending(&note("2026-11-14T09:51:00.000Z"), None, "0.30.0", now), Pending::StillRunning);
        // Old note, no result: it failed without saying why.
        let old = judge_pending(&note("2026-11-14T09:30:00.000Z"), None, "0.30.0", now);
        assert_eq!((failed(&old).code, failed(&old).vars["version"].as_str()), ("update.no_result", "0.31.0"));
        // A result is the helper's verdict, whatever the age.
        let busy = json!({ "outcome": "busy", "code": 1618 });
        let p = judge_pending(&note("2026-11-14T10:09:00.000Z"), Some(&busy), "0.30.0", now);
        assert_eq!((failed(&p).code, failed(&p).vars["exitCode"].as_str()), ("update.msi_busy", "1618"));
        assert!(failed(&p).message.contains("Another installation"));
        let odd = json!({ "outcome": "nonsense" });
        let p = judge_pending(&note("2026-11-14T09:00:00.000Z"), Some(&odd), "0.30.0", now);
        assert_eq!(failed(&p).code, "update.no_result");
        // A note from the future or without a usable time is not "recent".
        assert!(matches!(judge_pending(&note("2026-11-14T11:00:00.000Z"), None, "0.30.0", now), Pending::Failed(_)));
        assert!(matches!(judge_pending(&json!({ "version": "0.31.0" }), None, "0.30.0", now), Pending::Failed(_)));
        assert_eq!(judge_pending(&json!({ "nope": 1 }), None, "0.30.0", now), Pending::Clean);
    }

    /// Every verdict of the helper and every finding of Finora has its own registered code, its own message, and the values
    /// its text needs; the numbers are the ones of the Electron app.
    #[test]
    fn every_outcome_has_its_own_code_and_message() {
        let expect = [
            ("cancelled", "update.msi_cancelled"),
            ("busy", "update.msi_busy"),
            ("blocked", "update.msi_blocked"),
            ("failed", "update.msi_failed"),
            ("not_closed", "update.not_closed"),
            ("checksum", "update.install_checksum"),
            ("reboot", "update.reboot"),
            ("timeout", "update.msi_timeout"),
            ("no_installer", "update.msi_failed"),
        ];
        for (outcome, code) in expect {
            let result = json!({ "outcome": outcome, "code": 7 });
            let f = failed_update("1.2.3", "1.0.0", Some(&result)).unwrap();
            assert_eq!(f.code, code, "{outcome}");
            assert!(f.message.contains("1.2.3"), "{outcome}");
            assert_eq!((f.vars["version"].as_str(), f.vars["exitCode"].as_str()), ("1.2.3", "7"), "{outcome}");
        }
        // `ok` with the old version still running, and no (or unreadable) result.
        let ok = json!({ "outcome": "ok", "code": 0 });
        assert_eq!(failed_update("1.2.3", "1.0.0", Some(&ok)).unwrap().code, "update.version_unchanged");
        assert_eq!(failed_update("1.2.3", "1.0.0", None).unwrap().code, "update.no_result");
        assert_eq!(failed_update("1.2.3", "1.0.0", Some(&json!([1]))).unwrap().code, "update.no_result");
        // Windows Installer did not run: the code is shown as a dash.
        assert_eq!(update_failure(FailureKind::Failed, "1", -1).vars["exitCode"], "–");
        // The version that runs is the truth.
        assert_eq!(failed_update("1.0.0", "1.0.0", None), None);
        assert_eq!(failed_update("1.0.0", "1.0.1", Some(&ok)), None);
    }

    #[test]
    fn checks_and_downloads_that_stop_have_their_own_code() {
        assert_eq!(check_failed().code, "update.check_failed");
        let http = http_failure(503);
        assert_eq!((http.code, http.vars["status"].as_str()), ("update.http", "503"));
        let status = download_failure(DownloadError::Status(404)).unwrap();
        assert_eq!((status.code, status.vars["status"].as_str()), ("update.download_status", "404"));
        assert_eq!(download_failure(DownloadError::Checksum).unwrap().code, "update.download_checksum");
        for e in [DownloadError::Network, DownloadError::TooLarge, DownloadError::Io] {
            assert_eq!(download_failure(e).unwrap().code, "update.download_stopped", "{e:?}");
        }
        // Stopped by the person: no error.
        assert_eq!(download_failure(DownloadError::Cancelled), None);
    }

    #[test]
    fn a_release_that_cannot_be_trusted_has_its_own_codes() {
        let missing = signature_failure(&SignatureError::Missing);
        assert_eq!(missing.code, "update.signature_missing");
        assert!(missing.message.contains("release page"));
        let invalid = signature_failure(&SignatureError::Invalid("bad signature".into()));
        assert_eq!(invalid.code, "update.signature_invalid");
        assert!(invalid.message.contains("bad signature") && !invalid.message.contains("release page"));
        let mismatch = signature_failure(&SignatureError::Mismatch("another version".into()));
        assert_eq!(mismatch.code, "update.signature_mismatch");
        assert!(mismatch.message.contains("another version") && !mismatch.message.contains("release page"));
    }

    #[test]
    fn the_window_shows_a_code_for_each_of_its_outcomes() {
        let names: Vec<&str> = WINDOW_OUTCOMES.iter().map(|k| k.as_str()).collect();
        assert_eq!(names, ["cancelled", "busy", "blocked", "failed", "not_closed", "checksum", "timeout", "no_installer"]);
        // The names are what the helper writes: each one reads back to its own kind.
        for kind in WINDOW_OUTCOMES {
            assert_eq!(FailureKind::from_outcome(kind.as_str()), Some(kind));
        }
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
