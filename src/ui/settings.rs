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
    /// The texts of the two limits: receiving and sending.
    limits: Option<[SharedString; 2]>,
}

/// None when the text is the one that was shown.
fn changed_limit(text: &SharedString, shown: &SharedString) -> Result<Option<u32>, Msg> {
    let digits = text.trim();
    if digits == shown.as_str() {
        return Ok(None);
    }
    let is_number = !digits.is_empty() && digits.bytes().all(|it| it.is_ascii_digit());
    let limit = digits.parse().ok().filter(|it| is_number && *it <= MOST);
    limit.map(Some).ok_or(Msg::NotALimit)
}

impl Ui {
    pub fn fill_settings(&self) {
        self.settings.take();
        let data = self.data();
        data.set_autostart_known(false);
        data.set_start_at_login(false);
        data.set_show_notifications(!self.shared.state().muted);
        data.set_limits_known(false);
        data.set_limit_in("".into());
        data.set_limit_out("".into());
        self.read_settings();
    }

    /// Reads the settings for the open dialog.
    pub fn read_settings(&self) {
        let dialog = self.dialog.borrow().as_ref().map_or(0, |it| it.number);
        self.send(Command::ReadSettings { dialog });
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
        if let Some(limits) = settings.limits {
            let now = [limits.max_recv_kbps, limits.max_send_kbps];
            let now = now.map(|it| SharedString::from(it.to_string()));
            let before = shown.limits.replace(now.clone()).unwrap_or_default();
            if data.get_limit_in().trim() == before[0].as_str() {
                data.set_limit_in(now[0].clone());
            }
            if data.get_limit_out().trim() == before[1].as_str() {
                data.set_limit_out(now[1].clone());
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
        // They are only known together.
        let [receive, send] = shown.limits.clone().unwrap_or_default();
        let receive = changed_limit(&data.get_limit_in(), &receive);
        let send = changed_limit(&data.get_limit_out(), &send);
        let (Ok(receive), Ok(send)) = (receive, send) else {
            return self.show_problem(&Msg::NotALimit.into());
        };
        let (at_login, notifications) = (data.get_start_at_login(), data.get_show_notifications());
        let change = SettingsChange {
            autostart: shown.autostart.filter(|it| *it != at_login).map(|_| at_login),
            notifications: (notifications == self.shared.state().muted).then_some(notifications),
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

    pub fn settings_changed(
        &self,
        settings: &Settings,
        saved: &SettingsChange,
        problem: Option<Problem>,
    ) {
        statelog::log("settings", || json!({ "ok": problem.is_none() }));
        log_autostart(settings);
        if self.asked.get().is_some_and(|asked| self.is_number(asked)) {
            self.count_as_saved(saved);
            self.show_settings(settings);
        }
        self.answered(problem.map_or(Ok(None), Err), Self::close_dialog);
    }

    /// What was saved is in effect, also when it could not be read again.
    fn count_as_saved(&self, saved: &SettingsChange) {
        let mut shown = self.settings.borrow_mut();
        shown.autostart = saved.autostart.or(shown.autostart);
        if let Some([receive, send]) = &mut shown.limits {
            for (shown, saved) in [(receive, saved.limits.receive), (send, saved.limits.send)] {
                if let Some(limit) = saved {
                    *shown = limit.to_string().into();
                }
            }
        }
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
        let read = |text: &str| changed_limit(&text.into(), &"-1".into());
        assert_eq!((read("0"), read(" 9999999 ")), (Ok(Some(0)), Ok(Some(MOST))));
        // Whatever Syncthing has, nobody has to correct it to save something else.
        assert_eq!(read("-1"), Ok(None));
        for text in ["", " ", "-2", "+2", "1.5", "10000000", "99999999999", "1 000", "ten"] {
            assert_eq!(read(text), Err(Msg::NotALimit), "{text}");
        }
    }
}
