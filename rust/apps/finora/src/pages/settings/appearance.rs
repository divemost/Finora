//! Settings -> Appearance: theme, language, tray, hidden account numbers, graphics. Theme and language apply at once.
//! Also what the other sections of the General tab share: the catalog in force and the refresh after a change of format or language.
use crate::app::{s, with, Ctl};
use crate::view::Res;
use crate::{App, AppearanceState, Ov, ShellState, Tx};
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::rc::Rc;

/// Interface languages, each named in its own language (`LANGUAGES` of src/shared/languages.ts).
pub const LANGUAGES: [(&str, &str); 8] = [
    ("en", "English"),
    ("nl", "Nederlands"),
    ("fr", "Français"),
    ("de", "Deutsch"),
    ("es", "Español (España)"),
    ("es-419", "Español (Latinoamérica)"),
    ("pt-PT", "Português (Portugal)"),
    ("pt-BR", "Português (Brasil)"),
];
const THEMES: [&str; 3] = ["system", "light", "dark"];
const GRAPHICS: [&str; 3] = ["auto", "on", "off"];

pub fn wire(_ctl: &Rc<Ctl>, ui: &App) {
    let st = ui.global::<AppearanceState>();
    st.set_languages(ModelRc::new(VecModel::from(LANGUAGES.iter().map(|l| s(l.1)).collect::<Vec<_>>())));
    st.on_theme_chosen(|i| with(|c| c.set_pref(json!({ "theme": THEMES[(i as usize).min(2)] }))));
    st.on_language_chosen(|i| with(|c| c.set_pref(json!({ "language": LANGUAGES[(i as usize).min(7)].0 }))));
    st.on_tray_toggled(|on| with(|c| c.set_pref(json!({ "keepInTray": on }))));
    st.on_hide_numbers_toggled(|on| {
        with(|c| {
            c.run("settings.update", json!({ "hideAccountNumbers": on }), move |c, ui, res| {
                if let Err(e) = res {
                    ui.global::<AppearanceState>().set_hide_numbers(!on);
                    c.toast("error", c.error_shown(&e));
                }
            })
        })
    });
    st.on_graphics_chosen(|i| {
        with(|c| {
            if let Some(ui) = c.ui.upgrade() {
                ui.global::<AppearanceState>().set_restart_needed(true);
                c.show_graphics_hint(&ui, true);
            }
            c.set_pref(json!({ "graphics": GRAPHICS[(i as usize).min(2)] }));
        })
    });
    // The app ends its loop when the answer's `AppEvent::Restart` comes back (`Ctl::on_event`).
    st.on_restart(|| {
        with(|c| {
            c.run("app.restart", json!({}), |c, _, res| {
                if let Err(e) = res {
                    c.toast("error", c.error_shown(&e));
                }
            })
        })
    });
}

/// The page is opened: the preferences and the settings give the controls their values.
pub fn show(ctl: &Ctl, _ui: &App) {
    ctl.run("prefs.get", json!({}), |c, ui, res| {
        if let Ok(prefs) = res {
            c.show_prefs(ui, &prefs);
        }
    });
    ctl.run("settings.get", json!({}), |_, ui, res| {
        if let Ok(st) = res {
            ui.global::<AppearanceState>().set_hide_numbers(st["hideAccountNumbers"].as_bool().unwrap_or(false));
        }
    });
    ctl.run("app.info", json!({}), |c, ui, res| {
        if let Ok(info) = res {
            ui.global::<AppearanceState>().set_graphics_now_key(s(graphics_now_key(&info["graphics"])));
            c.show_graphics_hint(ui, ui.global::<AppearanceState>().get_restart_needed());
        }
    });
}

/// The locale key of what the graphics row says about this run (`GraphicsRow` of AppearanceSection.tsx); "" without a status.
fn graphics_now_key(status: &Value) -> String {
    match (status["hardware"].as_bool(), status["reason"].as_str()) {
        (Some(true), _) => "settings.graphics.nowOn".into(),
        (Some(false), reason) => format!("settings.graphics.nowOff.{}", reason.unwrap_or("setting")),
        (None, _) => String::new(),
    }
}

/// The same, now (the screenshots have no event loop).
pub fn load_now(ctl: &Ctl, ui: &App) {
    let call = |op: &str| kb_service::block_on(ctl.service.invoke(op, json!({})));
    if let Ok(st) = call("settings.get") {
        ui.global::<AppearanceState>().set_hide_numbers(st["hideAccountNumbers"].as_bool().unwrap_or(false));
        super::formats::set_currency(st["currency"].as_str().unwrap_or("EUR"));
    }
    if let Ok(info) = call("app.info") {
        ui.global::<AppearanceState>().set_graphics_now_key(s(graphics_now_key(&info["graphics"])));
    }
    if let Ok(prefs) = call("prefs.get") {
        ctl.show_prefs(ui, &prefs);
    }
}

pub fn on_data_changed(ctl: &Rc<Ctl>, ui: &App) {
    show(ctl, ui);
}

/// Index of `value` in `list`, 0 when it is none of them.
fn index_of(list: &[&str], value: &Value) -> i32 {
    list.iter().position(|v| value.as_str() == Some(*v)).unwrap_or(0) as i32
}

impl Ctl {
    /// Shows the preferences on the controls of Appearance, Formats and Security.
    pub fn show_prefs(&self, ui: &App, prefs: &Value) {
        let st = ui.global::<AppearanceState>();
        st.set_theme_index(index_of(&THEMES, &prefs["theme"]));
        st.set_language_index(LANGUAGES.iter().position(|l| prefs["language"].as_str() == Some(l.0)).unwrap_or(0) as i32);
        st.set_keep_in_tray(prefs["keepInTray"].as_bool().unwrap_or(false));
        st.set_graphics_index(index_of(&GRAPHICS, &prefs["graphics"]));
        let cat = &self.cat;
        let names: Vec<_> = GRAPHICS.iter().map(|g| s(cat.t(&format!("settings.graphics.{g}")))).collect();
        st.set_graphics_options(ModelRc::new(VecModel::from(names)));
        self.show_graphics_hint(ui, st.get_restart_needed());
        super::formats::show_prefs(self, ui, prefs);
        super::security::show_prefs(self, ui, prefs);
    }

    fn show_graphics_hint(&self, ui: &App, changed: bool) {
        let st = ui.global::<AppearanceState>();
        let tail = self.cat.t(if changed { "settings.graphics.restartHint" } else { "settings.graphics.hint" });
        let now_key = st.get_graphics_now_key();
        st.set_graphics_hint(s(if now_key.is_empty() { tail } else { format!("{} {tail}", self.cat.t(&now_key)) }));
    }

    /// Writes preferences and applies what changed: the theme and the language at once, the formats in every text.
    pub(crate) fn set_pref(&self, patch: Value) {
        self.run("prefs.update", patch.clone(), move |c, ui, res| c.prefs_saved(ui, &patch, res));
    }

    /// The answer of `prefs.update`: what changed is applied, a refusal is told and the controls go back to the saved values.
    fn prefs_saved(&self, ui: &App, patch: &Value, res: Res) {
        match res {
            Ok(prefs) => {
                if patch.get("theme").is_some() {
                    self.apply_theme(ui, prefs["theme"].as_str().unwrap_or("system"));
                }
                if patch.get("language").is_some() {
                    self.apply_language(ui, prefs["language"].as_str().unwrap_or("en"));
                }
                if patch.get("formats").is_some() {
                    self.apply_formats(ui, &prefs["formats"]);
                }
                self.show_prefs(ui, &prefs);
            }
            Err(e) => {
                self.toast("error", self.error_shown(&e));
                show(self, ui);
            }
        }
    }

    /// Light, dark, or the system's setting (the last value seen is kept in prefs.json for the first frame).
    fn apply_theme(&self, ui: &App, theme: &str) {
        let dark = match theme {
            "dark" => true,
            "light" => false,
            _ => match crate::titlebar::system_dark() {
                Some(now) => {
                    self.cache_pref("lastTheme", json!(if now { "dark" } else { "light" }));
                    now
                }
                None => ui.get_dark(),
            },
        };
        self.set_theme(ui, dark);
    }

    /// Every text follows the language: the texts of the .slint files at once (`Tx.rev`), the ones made in Rust by showing the
    /// page and the Overview again.
    fn apply_language(&self, ui: &App, code: &str) {
        self.cat.set_language(code);
        self.set_report_texts(ui);
        let tx = ui.global::<Tx>();
        tx.set_rev(tx.get_rev() + 1);
        ui.set_window_title(s(self.cat.t("app.name")));
        ui.global::<ShellState>().set_version_text(s(self.cat.tv("app.versionShort", &[("version", env!("CARGO_PKG_VERSION"))])));
        super::show(self, ui);
        let page = ui.global::<ShellState>().get_page();
        if page != "settings" {
            crate::pages::show(self, ui, &page);
        }
        self.refresh_security(ui);
        refresh_overview(ui);
    }
}

/// The Overview is read again (its texts and amounts are made in Rust): the month callback does that for the month on screen.
pub(super) fn refresh_overview(ui: &App) {
    let ov = ui.global::<Ov>();
    ov.invoke_month_changed(ov.get_year(), ov.get_month());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Config;
    use crate::prefs::Prefs;
    use crate::{DateCheck, Rules};
    use kb_i18n::Catalog;
    use kb_service::{block_on, AppService, CoreService};
    use slint::Model;
    use std::sync::Arc;

    #[test]
    fn a_new_language_from_prefs_update_re_renders_the_texts_made_in_rust() {
        crate::testkit::run(|| {
            let _window = crate::testkit::window();
            let ui = App::new().expect("ui");
            kb_ui::wire_rules!(&ui);
            let service: Arc<dyn AppService> = Arc::new(CoreService::temporary(true).expect("service"));
            let cfg = Config {
                data_dir: std::env::temp_dir().join("finora-z1-test"),
                today: (2026, 11, 15),
                #[cfg(feature = "dev-start")]
                fake_device: false,
                caption_inset: 148.0,
                device_in_service: false,
            };
            let prefs = Prefs { theme: "light".into(), language: "en".into(), ..Prefs::default() };
            let ctl = Ctl::attach(&ui, service.clone(), cfg, &prefs);
            let first = |ui: &App| ui.global::<AppearanceState>().get_graphics_options().row_data(0).unwrap().to_string();

            let saved = block_on(service.invoke("prefs.update", json!({ "language": "en" }))).unwrap();
            ctl.show_prefs(&ui, &saved);
            assert_eq!(first(&ui), Catalog::new("en").t("settings.graphics.auto"));
            let rev = ui.global::<Tx>().get_rev();

            let patch = json!({ "language": "nl" });
            ctl.prefs_saved(&ui, &patch, block_on(service.invoke("prefs.update", patch.clone())));
            assert_eq!(ctl.cat.lang(), "nl");
            assert_eq!(first(&ui), Catalog::new("nl").t("settings.graphics.auto"));
            assert_ne!(first(&ui), Catalog::new("en").t("settings.graphics.auto"));
            assert_eq!(ui.get_window_title(), Catalog::new("nl").t("app.name"));
            assert!(ui.global::<Tx>().get_rev() > rev);
            assert_eq!(ui.global::<Tx>().invoke_t("settings.theme".into(), 0), Catalog::new("nl").t("settings.theme"));

            assert!(!crate::app::restart_requested());
            ctl.on_event(&ui, kb_service::AppEvent::Restart);
            assert!(crate::app::restart_requested());
        });
    }
}
