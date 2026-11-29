//! FormDialog side actions: a ghost button at the left of the footer per action, `side-action(i)` with its index, Enter on
//! one presses it (and does not submit the form), and nothing is drawn when there are none. One test function per process.
use kb_ui::{shot, Gallery, SideAction};
use slint::platform::software_renderer::MinimalSoftwareWindow;
use slint::{ModelRc, VecModel};
use std::rc::Rc;

fn action(text: &str, hint: &str) -> SideAction {
    SideAction { text: text.into(), hint: hint.into() }
}

/// A gallery with its form open and the first field focused, and a Tab press (plus a frame, as the event loop would
/// draw one before the next key) that returns what Enter then reports.
fn open_form(window: &Rc<MinimalSoftwareWindow>, actions: Vec<SideAction>) -> Gallery {
    let ui = Gallery::new().unwrap();
    ui.set_case("none".into());
    ui.set_form_side_actions(ModelRc::new(VecModel::from(actions)));
    shot::open(window, &ui, 760, 820, 1.0);
    ui.set_form_open(true);
    ui
}

fn tab_enter(window: &Rc<MinimalSoftwareWindow>, ui: &Gallery, tabs: usize) -> String {
    for _ in 0..tabs {
        shot::press(window, "Tab");
        shot::pixels(window);
    }
    ui.set_last_event("".into());
    shot::press(window, "Enter");
    ui.get_last_event().to_string()
}

#[test]
fn side_actions_report_their_index() {
    let window = shot::install();

    // Without side actions the third stop after the first field is Cancel (name, amount, note, Cancel, Save).
    let ui = open_form(&window, vec![]);
    assert_eq!(tab_enter(&window, &ui, 3), "form-closed");

    // With two, they come first: Enter presses each (it does not submit the form), then Cancel follows.
    let ui = open_form(&window, vec![action("Archive", "Hides the account."), action("Other", "")]);
    assert_eq!(tab_enter(&window, &ui, 3), "side-action-0");
    assert_eq!(tab_enter(&window, &ui, 1), "side-action-1");
    assert_eq!(tab_enter(&window, &ui, 1), "form-closed");

    // After a question about an action was answered the owner asks for the focus back on it: it is taken once.
    let ui = open_form(&window, vec![action("Archive", "Hides the account."), action("Other", "")]);
    shot::pixels(&window);
    ui.set_form_focus_side(1);
    shot::pixels(&window);
    assert_eq!(ui.get_form_focus_side(), -1);
    ui.set_last_event("".into());
    shot::press(&window, "Enter");
    assert_eq!(ui.get_last_event(), "side-action-1");
}
