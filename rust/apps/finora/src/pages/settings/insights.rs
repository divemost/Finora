//! Settings -> Insights: the switch for the tips on the Overview (the preference `insights`) and "Show hidden tips again"
//! (`insights.restoreDismissed`), and the switch for new warnings (`notices.setEnabled`, see notices.rs).
use super::appearance::refresh_overview;
use super::transfer::call;
use crate::app::{s, with, Ctl};
use crate::{App, InsightsState};
use serde_json::{json, Value};
use slint::ComponentHandle;
use std::rc::Rc;

pub fn wire(_ctl: &Rc<Ctl>, ui: &App) {
    let st = ui.global::<InsightsState>();
    st.on_toggled(|on| with(|c| c.insights_toggled(on)));
    st.on_restore(|| with(|c| c.insights_restore()));
    st.on_warnings_toggled(|on| with(|c| c.warnings_toggled(on)));
}

/// The page is opened: the preference and the assistant setting give the switch and the hint.
pub fn show(ctl: &Ctl, _ui: &App) {
    call(ctl, "prefs.get", json!({}), |_, ui, res| {
        if let Ok(prefs) = res {
            // Not set means on (`DEFAULTS` of the preferences).
            ui.global::<InsightsState>().set_enabled(prefs["insights"].as_bool().unwrap_or(true));
        }
    });
    call(ctl, "settings.get", json!({}), |c, ui, res| {
        if let Ok(settings) = res {
            c.show_insights_hint(ui, &settings);
        }
    });
    call(ctl, "notices.state", json!({}), |_, ui, res| {
        if let Ok(state) = res {
            ui.global::<InsightsState>().set_warnings(state["enabled"].as_bool().unwrap_or(true));
        }
    });
}

pub fn on_data_changed(ctl: &Rc<Ctl>, ui: &App) {
    show(ctl, ui);
}

impl Ctl {
    fn show_insights_hint(&self, ui: &App, settings: &Value) {
        let assistant = settings["assistantEnabled"].as_bool().unwrap_or(false);
        ui.global::<InsightsState>().set_hint(s(self.cat.t(if assistant {
            "settings.insightsHint"
        } else {
            "settings.insightsHintLocal"
        })));
    }

    fn insights_toggled(self: &Rc<Self>, on: bool) {
        call(self, "prefs.update", json!({ "insights": on }), move |c, ui, res| match res {
            // The Overview shows or hides its tips.
            Ok(_) => refresh_overview(ui),
            Err(e) => {
                c.toast("error", c.error_shown(&e));
                ui.global::<InsightsState>().set_enabled(!on);
            }
        });
    }

    /// The switch changed: it is saved (`notices.setEnabled`, no change of the data, so no event), and the dot and the toasts
    /// follow at once.
    fn warnings_toggled(self: &Rc<Self>, on: bool) {
        call(self, "notices.setEnabled", json!({ "enabled": on }), move |c, ui, res| match res {
            Ok(_) => c.check_notices(),
            Err(e) => {
                c.toast("error", c.error_shown(&e));
                ui.global::<InsightsState>().set_warnings(!on);
            }
        });
    }

    fn insights_restore(self: &Rc<Self>) {
        call(self, "insights.restoreDismissed", json!({}), |c, _, res| match res {
            Ok(_) => c.toast("success", c.cat.t("settings.insightsRestored")),
            Err(e) => c.toast("error", c.error_shown(&e)),
        });
    }
}
