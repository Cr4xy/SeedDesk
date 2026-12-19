//! Declarative menu entries shared by commands and native tray adapters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuEntry {
    pub id: i32,
    pub label: String,
    pub enabled: bool,
    pub checked: Option<bool>,
    pub children: Vec<MenuEntry>,
}
impl MenuEntry {
    pub fn action(id: i32, label: impl Into<String>) -> Self {
        Self {
            id,
            label: label.into(),
            enabled: true,
            checked: None,
            children: Vec::new(),
        }
    }
}
