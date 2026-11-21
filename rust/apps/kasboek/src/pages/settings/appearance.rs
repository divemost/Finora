//! Settings -> Appearance: theme, language, tray, hidden account numbers, graphics. Theme and language apply at once.
//! Also what the other sections of the General tab share: the catalog in force and the refresh after a change of format or language.
use crate::app::{s, with, Ctl};
use crate::{App, AppearanceState, Ov, ShellState, Tx};
use kb_i18n::Catalog;
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::RefCell;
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

thread_local! {
    /// The catalog of the language chosen in this session, once the person changed it. `Ctl::cat` is fixed at start (it has no way to
    /// change language), so the sections of Settings read the text through `cat()`, and `Tx.t` is pointed at this one.
    static LIVE: RefCell<Option<Rc<Catalog>>> = const { RefCell::new(None) };
}

/// The catalog to speak with: the language the person switched to, else the one of the start.
pub(super) fn cat(ctl: &Ctl) -> Rc<Catalog> {
    LIVE.with(|l| l.borrow().clone()).unwrap_or_else(|| ctl.cat.clone())
}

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
                    c.toast("error", c.err_text(&e));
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
    // `app.restart` is B3's (the app ends its loop and starts again): until it lands the button says so.
    st.on_restart(|| with(|c| c.toast("error", c.cat.tv("native.opNotPorted", &[("op", "app.restart")]))));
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
}

/// The same, now (the screenshots have no event loop).
pub fn load_now(ctl: &Ctl, ui: &App) {
    let call = |op: &str| kb_service::block_on(ctl.service.invoke(op, json!({})));
    if let Ok(st) = call("settings.get") {
        ui.global::<AppearanceState>().set_hide_numbers(st["hideAccountNumbers"].as_bool().unwrap_or(false));
        super::formats::set_currency(st["currency"].as_str().unwrap_or("EUR"));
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
        let cat = cat(self);
        let names: Vec<_> = GRAPHICS.iter().map(|g| s(cat.t(&format!("settings.graphics.{g}")))).collect();
        st.set_graphics_options(ModelRc::new(VecModel::from(names)));
        self.show_graphics_hint(ui, st.get_restart_needed());
        super::formats::show_prefs(self, ui, prefs);
        super::security::show_prefs(self, ui, prefs);
    }

    fn show_graphics_hint(&self, ui: &App, changed: bool) {
        let cat = cat(self);
        let tail = cat.t(if changed { "settings.graphics.restartHint" } else { "settings.graphics.hint" });
        ui.global::<AppearanceState>().set_graphics_hint(s(tail));
    }

    /// Writes preferences and applies what changed: the theme and the language at once, the formats in every text.
    pub(crate) fn set_pref(&self, patch: Value) {
        self.run("prefs.update", patch.clone(), move |c, ui, res| match res {
            Ok(prefs) => {
                if patch.get("theme").is_some() {
                    c.apply_theme(ui, prefs["theme"].as_str().unwrap_or("system"));
                }
                if patch.get("language").is_some() {
                    c.apply_language(ui, prefs["language"].as_str().unwrap_or("en"));
                }
                if patch.get("formats").is_some() {
                    c.apply_formats(ui, &prefs["formats"]);
                }
                c.show_prefs(ui, &prefs);
            }
            Err(e) => {
                c.toast("error", c.err_text(&e));
                show(c, ui);
            }
        });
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
        let catalog = Rc::new(Catalog::new(code));
        LIVE.with(|l| *l.borrow_mut() = Some(catalog.clone()));
        let weak = Rc::downgrade(&catalog);
        let tx = ui.global::<Tx>();
        tx.on_t(move |key, _| weak.upgrade().map_or_else(|| key.clone(), |c| c.t(&key).into()));
        tx.set_rev(tx.get_rev() + 1);
        ui.set_window_title(s(catalog.t("app.name")));
        ui.global::<ShellState>().set_version_text(s(catalog.tv("app.versionShort", &[("version", env!("CARGO_PKG_VERSION"))])));
        super::show(self, ui);
        self.refresh_security(ui);
        refresh_overview(ui);
    }
}

/// The Overview is read again (its texts and amounts are made in Rust): the month callback does that for the month on screen.
pub(super) fn refresh_overview(ui: &App) {
    let ov = ui.global::<Ov>();
    ov.invoke_month_changed(ov.get_year(), ov.get_month());
}
