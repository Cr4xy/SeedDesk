//! What the list says of a trashed item: the folder it was in and when it was deleted, and the
//! order by either of them.
use super::*;

/// Every displayed item by the path of its payload, which is the path its row has.
pub(super) type Places = HashMap<PathBuf, usize>;

impl App {
    pub(super) fn index_trash_rows(&mut self) {
        self.trash_places = self
            .trash_items
            .iter()
            .enumerate()
            .map(|(index, item)| (item.entry.path.clone(), index))
            .collect();
    }

    fn trash_row(&self, entry: &Entry) -> Option<&crate::trash::Item> {
        self.trash_items.get(*self.trash_places.get(&entry.path)?)
    }

    /// The folder a trashed item was in, or that nothing says where that was.
    pub fn original_location_text(&self, entry: &Entry) -> String {
        self.trash_row(entry)
            .and_then(|item| item.original.as_deref()?.parent())
            .map_or_else(
                || ui::text("trash.original.unknown").to_owned(),
                |folder| folder.to_string_lossy().into_owned(),
            )
    }

    /// When it was deleted, in the person's own way of writing dates. The date Trash keeps is
    /// already the local one of that moment.
    pub fn deleted_text(&self, entry: &Entry) -> String {
        self.trash_row(entry)
            .and_then(crate::trash::Item::deleted_at)
            .map_or_else(String::new, |(civil, _)| crate::regional::date_time(civil))
    }

    /// The order of two listed entries by the chosen column, where that is one only Trash has.
    pub(super) fn trash_order(&self, left: &Entry, right: &Entry) -> Option<std::cmp::Ordering> {
        if !matches!(self.sort.column, Column::Original | Column::Deleted) {
            return None;
        }
        let items = [left, right].map(|entry| self.trash_row(entry));
        let [left, right] = items;
        Some(if self.sort.column == Column::Deleted {
            let at = |item: Option<&crate::trash::Item>| {
                let (civil, second) = item?.deleted_at()?;
                let day = (civil.year, civil.month, civil.day);
                Some((day, civil.hour, civil.minute, second))
            };
            at(left).cmp(&at(right))
        } else {
            let folder = |item: Option<&crate::trash::Item>| {
                item.and_then(|item| item.original.as_deref()?.parent())
                    .map(|folder| folder.to_string_lossy().into_owned())
                    .unwrap_or_default()
            };
            files::natural_cmp(&folder(left), &folder(right))
        })
    }

    /// The order of the place being entered. Trash shows when something was deleted instead of
    /// when it was changed, and keeps an order of its own for as long as the window is open.
    pub(super) fn sort_of_place(&self) -> Sort {
        if !self.in_trash() {
            return self.folder_sort;
        }
        self.trash_sort.unwrap_or(match self.folder_sort.column {
            Column::Modified => Sort::new(Column::Deleted, self.folder_sort.ascending),
            _ => self.folder_sort,
        })
    }
}

#[cfg(test)]
#[path = "trash_rows_tests.rs"]
mod tests;
