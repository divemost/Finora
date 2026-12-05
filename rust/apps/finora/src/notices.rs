//! New warnings as notices inside the window, never as system notifications (nothing here calls an operating-system
//! notification, plays a sound, flashes the window or sets a badge). A warning (`alerts.list`: a budget nearly spent or over, a
//! balance that may go below zero) is *new* until it has been seen: the Overview was shown with it while the window was in
//! front, or "Show" on its toast was pressed. The seen keys are in the encrypted database (Finora's own operations `notices.*` of
//! kb-service; they show which budget is over) and only keys that are still current are kept.
//!
//! What a new warning does (`notice_action`): a dot on the Overview item, always; a toast only when the window is in front and
//! unlocked, on a page other than the Overview, with no dialog open (its focus trap would keep the button out of reach). On the
//! Overview the warnings are marked seen at once. The switch (`notices.setEnabled`, default on) turns the toast and the dot off; the
//! rows on the Overview stay.
use crate::app::{s, with, Ctl};
use crate::{view, App, PageFocus, ShellState};
use kb_core::alerts::prune_seen;
use serde_json::{json, Value};
use slint::{ComponentHandle, TimerMode};
use std::collections::HashSet;
use std::time::Duration;

/// How often the warnings are looked at again (a balance warning depends on the date).
const CHECK_EVERY: Duration = Duration::from_secs(10 * 60);

/// How long a request to focus the heading of the new page waits for the page to show.
const LAPSE: Duration = Duration::from_millis(500);

/// The most keys one `notices.markSeen` takes.
const SEEN_PER_CALL: usize = 200;

/// A current warning: its key, its sentence and the page its Overview row opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning {
    pub key: String,
    pub text: String,
    pub page: &'static str,
}

/// The window is in front: the one the person is typing in, not minimised, hidden or behind other windows.
pub fn window_in_front(focused: bool, minimised: bool) -> bool {
    focused && !minimised
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeAction {
    None,
    Seen,
    Toast,
}

/// What is going on when new warnings are looked at.
pub struct Situation<'a> {
    pub enabled: bool,
    /// How many warnings are new.
    pub count: usize,
    pub unlocked: bool,
    pub in_front: bool,
    pub page: &'a str,
    pub dialog_open: bool,
}

/// What to do with the new warnings right now:
///  - nothing while the switch is off, there are none, the app is locked or the window is not in front (the dot waits for it);
///  - on the Overview: they are marked seen, no toast (the rows are in view);
///  - on another page: one toast, but not while a dialog is open.
pub fn notice_action(s: &Situation) -> NoticeAction {
    if !s.enabled || s.count == 0 || !s.unlocked || !s.in_front {
        NoticeAction::None
    } else if s.page == "overview" {
        NoticeAction::Seen
    } else if s.dialog_open {
        NoticeAction::None
    } else {
        NoticeAction::Toast
    }
}

/// The Overview item's accessible name: "Overview, 2 new warnings" (the dot itself has no name).
pub fn overview_label(name: &str, count: usize, new_text: &str) -> String {
    if count == 0 {
        name.to_owned()
    } else {
        format!("{name}, {new_text}")
    }
}

#[derive(Default)]
pub(crate) struct State {
    enabled: bool,
    focused: bool,
    minimised: bool,
    /// Every current warning, in the order of the list.
    current: Vec<Warning>,
    /// The seen keys, as the service keeps them (pruned).
    seen: Vec<String>,
    /// Warnings announced in a toast since the program started: they stay new (the dot) but never pop up twice, not even after a
    /// lock.
    toasted: HashSet<String>,
    /// The warning toast on screen: its id and the keys it speaks of.
    toast: Option<(i32, Vec<String>)>,
    /// The number of the latest `check_notices`: the answer of an earlier one (or of one before a lock) is dropped.
    check_gen: u64,
    /// How many answers were used, for the tests.
    #[cfg(test)]
    loads: u32,
}

impl State {
    fn unseen(&self) -> Vec<Warning> {
        if !self.enabled {
            return Vec::new();
        }
        self.current.iter().filter(|w| !self.seen.contains(&w.key)).cloned().collect()
    }
}

impl Ctl {
    /// After the first unlocked frame: look at the warnings now and every 10 minutes.
    pub(crate) fn start_notices(&self) {
        self.notice_timer.start(TimerMode::Repeated, CHECK_EVERY, || with(|c| c.check_notices()));
        self.check_notices();
    }

    /// The app locks: what was known of the warnings is dropped, and the dot goes. What was announced stays announced.
    pub(crate) fn stop_notices(&self, ui: &App) {
        self.notice_timer.stop();
        self.dialog_timer.stop();
        {
            let mut st = self.notices.borrow_mut();
            let kept = State {
                focused: st.focused,
                minimised: st.minimised,
                toasted: std::mem::take(&mut st.toasted),
                check_gen: st.check_gen + 1,
                #[cfg(test)]
                loads: st.loads,
                ..State::default()
            };
            *st = kept;
        }
        let shell = ui.global::<ShellState>();
        shell.set_overview_dot(false);
        shell.set_overview_label(s(""));
    }

    /// The window got or lost the keyboard focus, or was minimised or restored.
    pub(crate) fn window_changed(&self, focused: bool, minimised: bool) {
        {
            let mut st = self.notices.borrow_mut();
            if (st.focused, st.minimised) == (focused, minimised) {
                return;
            }
            st.focused = focused;
            st.minimised = minimised;
        }
        self.refresh_notices();
    }

    /// Reads the switch, the seen keys and the warnings, and acts on what is new. Only the answer of the latest check counts.
    pub(crate) fn check_notices(&self) {
        let generation = {
            let mut st = self.notices.borrow_mut();
            st.check_gen += 1;
            st.check_gen
        };
        self.run("notices.state", json!({}), move |c, _, state| {
            let Ok(state) = state else { return };
            if c.notices.borrow().check_gen != generation {
                return;
            }
            c.run("alerts.list", json!({}), move |c, ui, alerts| {
                let latest = c.notices.borrow().check_gen == generation;
                if let (Ok(alerts), true, true) = (alerts, ui.get_screen() == "shell", latest) {
                    c.notices_loaded(&state, &alerts);
                }
            });
        });
    }

    fn notices_loaded(&self, state: &Value, alerts: &Value) {
        let main = self.main_currency();
        let current: Vec<Warning> = alerts
            .as_array()
            .into_iter()
            .flatten()
            .map(|a| Warning {
                key: a["key"].as_str().unwrap_or("").to_owned(),
                text: view::alert_text(&self.cat, &self.fmt.borrow(), &main, a),
                page: if a["kind"] == "budget" { "budgets" } else { "recurring" },
            })
            .collect();
        {
            let mut st = self.notices.borrow_mut();
            st.enabled = state["enabled"].as_bool().unwrap_or(true);
            st.current = current;
            st.seen = strings(&state["seen"]);
            #[cfg(test)]
            {
                st.loads += 1;
            }
        }
        self.refresh_notices();
    }

    /// Shows the dot and, when the rules say so, the toast or the "seen".
    pub(crate) fn refresh_notices(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let unseen = self.notices.borrow().unseen();
        let shell = ui.global::<ShellState>();
        shell.set_overview_dot(!unseen.is_empty());
        shell.set_overview_label(s(if unseen.is_empty() {
            String::new()
        } else {
            overview_label(&self.cat.t("nav.overview"), unseen.len(), &self.new_warnings_text(unseen.len()))
        }));
        let (enabled, in_front) = {
            let st = self.notices.borrow();
            (st.enabled, window_in_front(st.focused, st.minimised))
        };
        let page = shell.get_page();
        let action = notice_action(&Situation {
            enabled,
            count: unseen.len(),
            unlocked: ui.get_screen() == "shell",
            in_front,
            page: &page,
            dialog_open: self.dialog_is_open(),
        });
        match action {
            NoticeAction::None => {}
            NoticeAction::Seen => self.mark_warnings_seen(unseen.iter().map(|w| w.key.clone()).collect()),
            NoticeAction::Toast => self.warning_toast(unseen),
        }
    }

    fn new_warnings_text(&self, count: usize) -> String {
        self.cat.tn("notices.new", Some(count as i64), &[])
    }

    /// One toast for the warnings that were not announced yet: the warning itself with "Show" for one, the count for more. Its
    /// button does nothing while a dialog is open (its focus trap), and the toast goes when a dialog opens.
    fn warning_toast(&self, unseen: Vec<Warning>) {
        let fresh: Vec<Warning> = {
            let mut st = self.notices.borrow_mut();
            let fresh: Vec<Warning> = unseen.into_iter().filter(|w| !st.toasted.contains(&w.key)).collect();
            st.toasted.extend(fresh.iter().map(|w| w.key.clone()));
            fresh
        };
        let action = self.cat.t("notices.show");
        let keys: Vec<String> = fresh.iter().map(|w| w.key.clone()).collect();
        let id = match fresh.as_slice() {
            [] => return,
            [only] => {
                let (key, page) = (only.key.clone(), only.page);
                self.action_toast("warning", only.text.clone(), action, move |c| {
                    if c.dialog_is_open() {
                        return;
                    }
                    c.mark_warnings_seen(vec![key]);
                    c.go(page);
                    c.focus_page_heading();
                })
            }
            many => self.action_toast("warning", self.new_warnings_text(many.len()), action, |c| {
                if c.dialog_is_open() {
                    return;
                }
                c.go("overview");
                c.focus_page_heading();
            }),
        };
        self.notices.borrow_mut().toast = Some((id, keys));
        self.dialog_timer.start(TimerMode::Repeated, Duration::from_millis(250), || with(|c| c.watch_warning_toast()));
    }

    /// While a warning toast is on screen: it goes when a dialog opens (its button would be out of reach), and the watch ends
    /// when the toast is gone.
    fn watch_warning_toast(&self) {
        let id = self.notices.borrow().toast.as_ref().map(|(id, _)| *id);
        match id {
            Some(id) if self.action_toast_shown(id) => {
                if self.dialog_is_open() {
                    self.take_action_toast(id);
                    self.notices.borrow_mut().toast = None;
                    self.dialog_timer.stop();
                }
            }
            _ => {
                self.notices.borrow_mut().toast = None;
                self.dialog_timer.stop();
            }
        }
    }

    /// After a toast button moved the person to another page: the keyboard focus goes to that page's heading (the button it was on
    /// has gone). The heading that shows takes the request; a page without one lets it lapse.
    fn focus_page_heading(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        ui.global::<PageFocus>().set_pending(true);
        self.focus_timer.start(TimerMode::SingleShot, LAPSE, || {
            with(|c| {
                if let Some(ui) = c.ui.upgrade() {
                    ui.global::<PageFocus>().set_pending(false);
                }
            })
        });
    }

    /// These warnings were seen: the service remembers them (encrypted, only the ones still current). A toast that speaks of one
    /// of them goes.
    fn mark_warnings_seen(&self, mut keys: Vec<String>) {
        let toast = {
            let mut st = self.notices.borrow_mut();
            let current: Vec<String> = st.current.iter().map(|w| w.key.clone()).collect();
            let all: Vec<String> = st.seen.iter().cloned().chain(keys.iter().cloned()).collect();
            let kept = prune_seen(&all, &current);
            if kept == st.seen {
                return;
            }
            st.seen = kept;
            let spoken_of = st.toast.as_ref().is_some_and(|(_, spoken)| spoken.iter().any(|k| keys.contains(k)));
            if spoken_of {
                st.toast.take().map(|(id, _)| id)
            } else {
                None
            }
        };
        if let Some(id) = toast {
            self.take_action_toast(id);
        }
        // The service takes the newest 200 at most, as it keeps no more.
        keys.drain(..keys.len().saturating_sub(SEEN_PER_CALL));
        self.run("notices.markSeen", json!({ "keys": keys }), |c, _, res| {
            if let Ok(res) = res {
                c.notices.borrow_mut().seen = strings(&res["seen"]);
                c.refresh_notices();
            }
        });
        self.refresh_notices();
    }
}

fn strings(list: &Value) -> Vec<String> {
    list.as_array().into_iter().flatten().filter_map(|k| k.as_str().map(str::to_owned)).collect()
}

#[cfg(test)]
mod tests;
