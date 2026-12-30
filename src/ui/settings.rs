//! The dialog of the settings. What is in it counts after Save.

use super::{Ui, with};
use crate::edit::LimitChange;
use crate::gen_ui::{Data, DialogKind};
use crate::problem::{Msg, Problem};
use crate::statelog;
use crate::worker::{Command, Settings, SettingsChange};
use serde_json::json;
use slint::SharedString;
use std::rc::Rc;

const MOST: u32 = 9_999_999;

pub fn connect(ui: &Rc<Ui>, data: &Data) {
    let weak = Rc::downgrade(ui);
    data.on_save_settings(move || with(&weak, |ui| ui.save_settings()));
}

/// The settings that are in effect, as far as they are known by now.
#[derive(Default)]
pub struct Shown {
    autostart: Option<bool>,
    notifications: Option<bool>,
    /// Receiving and sending.
    limits: Option<[i64; 2]>,
}

fn is_limit(text: &str, limit: i64) -> bool {
    text.trim().parse() == Ok(limit)
}

/// None when it is the limit in effect or that one is not known.
fn changed_limit(text: &str, shown: Option<i64>) -> Result<Option<u32>, Msg> {
    if shown.is_none_or(|it| is_limit(text, it)) {
        return Ok(None);
    }
    let digits = text.trim();
    let is_number = !digits.is_empty() && digits.bytes().all(|it| it.is_ascii_digit());
    let limit = digits.parse().ok().filter(|it| is_number && *it <= MOST);
    limit.map(Some).ok_or(Msg::NotALimit)
}

impl Ui {
    pub fn fill_settings(&self) {
        let on = !self.shared.state().muted;
        self.settings.replace(Shown { notifications: Some(on), ..Default::default() });
        let data = self.data();
        data.set_autostart_known(false);
        data.set_start_at_login(false);
        data.set_show_notifications(on);
        data.set_limits_known(false);
        data.set_limit_in("".into());
        data.set_limit_out("".into());
        self.read_settings();
    }

    /// Reads the settings for the open dialog.
    pub fn read_settings(&self) {
        let number = self.dialog.borrow().as_ref().map(|it| it.number);
        if let Some(dialog) = number {
            self.send(Command::ReadSettings { dialog });
        }
    }

    pub fn settings_read(&self, dialog: u64, settings: &Settings) {
        log_autostart(settings);
        if self.is_number(dialog) {
            self.show_settings(settings);
            if let Err(problem) = &settings.autostart {
                self.show_problem(problem);
            }
        }
    }

    /// What the user has edited stays.
    fn show_settings(&self, settings: &Settings) {
        let data = self.data();
        let mut shown = self.settings.borrow_mut();
        if let Ok(on) = settings.autostart {
            if shown.autostart.is_none_or(|it| it == data.get_start_at_login()) {
                data.set_start_at_login(on);
            }
            shown.autostart = Some(on);
            data.set_autostart_known(true);
        }
        let on = settings.notifications;
        if shown.notifications.replace(on).is_none_or(|it| it == data.get_show_notifications()) {
            data.set_show_notifications(on);
        }
        if let Some(limits) = settings.limits {
            let now = [limits.max_recv_kbps, limits.max_send_kbps];
            let before = shown.limits.replace(now);
            let is_same = |text: SharedString, at: usize| {
                before.is_none_or(|before| is_limit(&text, before[at]))
            };
            if is_same(data.get_limit_in(), 0) {
                data.set_limit_in(now[0].to_string().into());
            }
            if is_same(data.get_limit_out(), 1) {
                data.set_limit_out(now[1].to_string().into());
            }
            data.set_limits_in_lan(limits.limit_bandwidth_in_lan);
            data.set_limits_known(true);
        }
    }

    fn save_settings(&self) {
        let data = self.data();
        if !self.is_open(DialogKind::Settings) || data.get_changing() {
            return;
        }
        let shown = self.settings.borrow();
        let receive = changed_limit(&data.get_limit_in(), shown.limits.map(|it| it[0]));
        let send = changed_limit(&data.get_limit_out(), shown.limits.map(|it| it[1]));
        let (Ok(receive), Ok(send)) = (receive, send) else {
            return self.show_problem(&Msg::NotALimit.into());
        };
        let (at_login, notifications) = (data.get_start_at_login(), data.get_show_notifications());
        let change = SettingsChange {
            autostart: shown.autostart.is_some_and(|it| it != at_login).then_some(at_login),
            notifications: shown
                .notifications
                .is_some_and(|it| it != notifications)
                .then_some(notifications),
            limits: LimitChange { receive, send },
        };
        drop(shown);
        if change == SettingsChange::default() {
            return self.close_dialog();
        }
        data.set_changing(true);
        data.set_message("".into());
        self.asked.set(self.dialog.borrow().as_ref().map(|it| it.number));
        self.send(Command::ChangeSettings { syncthing: self.seen_syncthing(), change });
    }

    pub fn settings_changed(&self, settings: &Settings, problem: Option<Problem>) {
        statelog::log("settings", || json!({ "ok": problem.is_none() }));
        log_autostart(settings);
        if self.asked.get().is_some_and(|asked| self.is_number(asked)) {
            self.show_settings(settings);
        }
        self.answered(problem.map_or(Ok(None), Err), Self::close_dialog);
    }
}

fn log_autostart(settings: &Settings) {
    if let Ok(on) = settings.autostart {
        statelog::log("autostart", || json!({ "on": on }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_limit_is_a_whole_number() {
        let read = |text: &str| changed_limit(text, Some(-1));
        assert_eq!((read("0"), read(" 9999999 ")), (Ok(Some(0)), Ok(Some(MOST))));
        // Whatever Syncthing has, nobody has to correct it to save something else.
        assert_eq!(read("-1"), Ok(None));
        assert_eq!(changed_limit(" 00512", Some(512)), Ok(None));
        assert_eq!(changed_limit("", None), Ok(None), "not known");
        for text in ["", " ", "-2", "+2", "1.5", "10000000", "99999999999", "1 000", "ten"] {
            assert_eq!(read(text), Err(Msg::NotALimit), "{text}");
        }
    }
}
