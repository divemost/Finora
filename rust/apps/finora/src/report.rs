//! The log and the problem report: Settings -> About (open the log folder, save the log), the report dialog, and the "Report"
//! buttons that error texts and error toasts carry. The text of a report, the saved files and the GitHub address come from the
//! service's own operations (`log.*`, `report.*`, kb-service `ops/report.rs`); this file only shows them. There is no clipboard
//! in Finora, so the dialog has no Copy button: the text of the preview can be selected and copied with the keyboard.
use crate::app::{s, with, Ctl};
use crate::pages::settings::transfer::call;
use crate::{App, ErrorReport, ModalWatch, ReportState, UiText};
use kb_core::error_codes::code_in;
use serde_json::{json, Value};
use slint::{ComponentHandle, Timer, TimerMode};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

/// What the person may write under "What happened?" (UTF-16 units: the service refuses more).
const WHAT_MAX: usize = 2000;
/// How long after the last key the preview is made again.
const PREVIEW_DELAY: Duration = Duration::from_millis(200);

/// What the controller keeps for the report dialog.
#[derive(Default)]
pub(crate) struct ReportCtl {
    /// The public code of the error being reported; none for a general report.
    code: RefCell<Option<String>>,
    /// The number of the latest preview: an answer of an earlier one is dropped.
    seq: Cell<u64>,
    timer: Timer,
}

pub fn wire(_ctl: &Rc<Ctl>, ui: &App) {
    let rules = ui.global::<ErrorReport>();
    rules.on_code_in(|text| code_in(&text).unwrap_or("").into());
    rules.on_open(|code| with(|c| c.open_report((!code.is_empty()).then(|| code.to_string()))));
    let state = ui.global::<ReportState>();
    state.on_edited(|| with(|c| c.what_edited()));
    state.on_save(|| with(|c| c.save_report()));
    state.on_github(|| with(|c| c.report_on_github()));
    state.on_close(|| with(|c| c.close_report()));
}

impl Ctl {
    /// The words of the design system's own buttons, in the language of the app.
    pub(crate) fn set_report_texts(&self, ui: &App) {
        let report = ui.global::<ErrorReport>();
        report.set_label(s(self.cat.t("report.action")));
        report.set_description(s(self.cat.t("report.reportThis")));
        let words = ui.global::<UiText>();
        words.set_modal_close(s(self.cat.t("modal.close")));
        words.set_modal_discard_ask(s(self.cat.t("modal.discardAsk")));
        words.set_modal_keep_editing(s(self.cat.t("modal.keepEditing")));
        words.set_modal_discard(s(self.cat.t("modal.discard")));
    }

    /// Whether a dialog (this one or another) holds the keyboard focus.
    pub(crate) fn dialog_is_open(&self) -> bool {
        self.ui.upgrade().is_some_and(|ui| ui.global::<ReportState>().get_open() || ui.global::<ModalWatch>().invoke_open())
    }

    /// Opens the report dialog for the error with this public code (none: a general report).
    pub(crate) fn open_report(self: &Rc<Self>, code: Option<String>) {
        let Some(ui) = self.ui.upgrade() else { return };
        let state = ui.global::<ReportState>();
        if state.get_open() {
            return;
        }
        *self.report.code.borrow_mut() = code;
        state.set_what(s(""));
        state.set_preview(s(""));
        state.set_failure(s(""));
        state.set_open(true);
        self.refresh_report();
    }

    pub(crate) fn close_report(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        self.report.timer.stop();
        // An answer that is still on its way is not wanted any more.
        self.report.seq.set(self.report.seq.get() + 1);
        let state = ui.global::<ReportState>();
        state.set_open(false);
        state.set_what(s(""));
        let report = ui.global::<ErrorReport>();
        report.set_closed(report.get_closed() + 1);
    }

    /// The input of the report operations.
    fn report_input(&self) -> Value {
        let what = self.ui.upgrade().map(|ui| ui.global::<ReportState>().get_what().to_string()).unwrap_or_default();
        let mut input = serde_json::Map::new();
        if let Some(code) = self.report.code.borrow().as_ref() {
            input.insert("errorCode".into(), json!(code));
        }
        if !what.trim().is_empty() {
            input.insert("what".into(), json!(what));
        }
        Value::Object(input)
    }

    /// The person typed under "What happened?": the preview follows a moment later.
    fn what_edited(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let state = ui.global::<ReportState>();
        let what = state.get_what().to_string();
        if what.encode_utf16().count() > WHAT_MAX {
            let mut units = 0;
            let kept: String = what
                .chars()
                .take_while(|c| {
                    units += c.len_utf16();
                    units <= WHAT_MAX
                })
                .collect();
            state.set_what(s(kept));
        }
        self.report.timer.start(TimerMode::SingleShot, PREVIEW_DELAY, || with(|c| c.refresh_report()));
    }

    /// Makes the text of the report again (in the background) and shows it.
    pub(crate) fn refresh_report(&self) {
        let seq = self.report.seq.get() + 1;
        self.report.seq.set(seq);
        call(self, "report.build", self.report_input(), move |c, ui, res| {
            if c.report.seq.get() != seq {
                return;
            }
            let state = ui.global::<ReportState>();
            match res {
                Ok(v) => {
                    state.set_failure(s(""));
                    state.set_preview(s(v["text"].as_str().unwrap_or("")));
                }
                Err(e) => {
                    state.set_preview(s(""));
                    state.set_failure(s(c.error_shown(&e)));
                }
            }
        });
    }

    fn save_report(&self) {
        call(self, "report.save", self.report_input(), |c, _, res| match res {
            Ok(v) if v["saved"] == true => c.toast("success", c.cat.t("report.saved")),
            Ok(_) => {}
            Err(e) => c.toast("error", c.error_shown(&e)),
        });
    }

    fn report_on_github(&self) {
        call(self, "report.openIssue", self.report_input(), |c, _, res| match res {
            Ok(v) if v["ok"] == true => {}
            Ok(_) => c.toast("error", c.cat.t("report.openFailed")),
            Err(e) => c.toast("error", c.error_shown(&e)),
        });
    }

    /// Settings -> About, "Open log folder".
    pub(crate) fn open_log_folder(&self) {
        call(self, "log.openFolder", json!({}), |c, _, res| match res {
            Ok(v) if v["ok"] == true => {}
            Ok(_) => c.toast("error", c.cat.t("settings.logFolderFailed")),
            Err(e) => c.toast("error", c.error_shown(&e)),
        });
    }

    /// Settings -> About, "Save log…".
    pub(crate) fn save_log(&self) {
        call(self, "log.save", json!({}), |c, _, res| match res {
            Ok(v) if v["saved"] == true => c.toast("success", c.cat.t("settings.logSaved")),
            Ok(_) => {}
            Err(e) => c.toast("error", c.error_shown(&e)),
        });
    }
}

#[cfg(test)]
mod tests;
