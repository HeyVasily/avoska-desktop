//! What went wrong, for the user. The text of `what` is in `ui/strings.slint`, where it is
//! translated; `detail` is an error text of Syncthing or the system, or a path.

pub use crate::gen_ui::Msg;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Problem {
    pub what: Msg,
    pub detail: String,
}

impl Problem {
    pub fn new(what: Msg, detail: impl ToString) -> Self {
        Self { what, detail: detail.to_string() }
    }
}

impl From<Msg> for Problem {
    fn from(what: Msg) -> Self {
        Self { what, detail: String::new() }
    }
}
