use super::*;
use crate::test_helpers::{rect_centre, seeded_app, Directory};
use crate::trash::{self, tests::Fixture};
use crate::{inspect, layout};

struct Window {
    trash: Fixture,
    _home: Directory,
    app: App,
}

impl Window {
    /// Trash with items of `(folder, name, deleted)`; no date leaves the record unreadable.
    fn new(label: &str, items: &[(&str, &str, Option<&str>)]) -> Self {
        let trash = Fixture::new(label);
        for (folder, name, deleted) in items {
            let folder = trash.root.join(folder);
            std::fs::create_dir_all(&folder).unwrap();
            let path = folder.join(name);
            seeddesk_atomic_file::write(&path, name.as_bytes()).unwrap();
            let item = trash.put(&path).unwrap();
            let kept = String::from_utf8(trash.metadata(&item)).unwrap();
            let dated = match deleted {
                Some(deleted) => kept
                    .lines()
                    .map(|line| match line.strip_prefix("DeletionDate=") {
                        Some(_) => format!("DeletionDate={deleted}\n"),
                        None => format!("{line}\n"),
                    })
                    .collect(),
                None => "nothing".to_owned(),
            };
            trash.write_metadata(&item, dated.as_bytes());
        }
        let (home, mut app) = seeded_app(label, &[], &[("a.txt", b"a")]);
        app.resized(1100, 700);
        let mut window = Self {
            trash,
            _home: home,
            app,
        };
        window.enter();
        window
    }

    fn enter(&mut self) {
        self.app.go(Path::new(trash::VIEW));
        self.app.finish_fixture_listing();
        self.app.apply_trash_listing(self.trash.listing());
    }
}

const ITEMS: [(&str, &str, Option<&str>); 4] = [
    ("work", "b.txt", Some("2026-03-02T09:00:00")),
    ("home", "a.txt", Some("2026-03-02T09:00:30")),
    ("work", "c.txt", Some("2025-12-31T23:59:00")),
    ("lost", "d.txt", None),
];

#[test]
fn trash_shows_where_things_were_and_when_they_went() {
    let window = Window::new("trash-columns", &ITEMS);
    let app = &window.app;
    let list = layout::compute(app).list;
    assert_eq!(
        list.active_columns
            .iter()
            .map(|column| column.heading())
            .collect::<Vec<_>>(),
        ["Name", "Original Location", "Size", "Deleted"]
    );
    let row = app.rows().position(|row| row.name == "b.txt").unwrap();
    let entry = app.entry_named("b.txt").clone();
    let folder = window.trash.root.join("work").display().to_string();
    assert_eq!(app.original_location_text(&entry), folder);
    let date = crate::regional::date_time(crate::localtime::Civil {
        year: 2026,
        month: 3,
        day: 2,
        hour: 9,
        minute: 0,
    });
    assert_eq!(app.deleted_text(&entry), date);
    for (column, said) in [(1, &folder), (3, &date)] {
        let cell = list.table.cell(column, list.table.row(row));
        let (x, y) = rect_centre(cell);
        let seen = serde_json::to_string(&inspect::payload(app, x, y).unwrap()).unwrap();
        assert!(seen.contains(said.as_str()), "{said} in {seen}");
    }
    let lost = app
        .rows()
        .find(|row| app.deleted_text(row).is_empty())
        .unwrap();
    assert_eq!(app.original_location_text(lost), "Unknown");
    for view in [View::Preview, View::Grid, View::List] {
        let mut window = Window::new("trash-columns-views", &ITEMS[..1]);
        window.app.set_view(view);
        let _ = crate::test_helpers::render_pixels(&window.app, true);
    }
}

#[test]
fn trash_is_ordered_by_its_own_columns_and_folders_keep_theirs() {
    let mut window = Window::new("trash-order", &ITEMS);
    let app = &mut window.app;
    app.sort_by(Column::Deleted);
    assert!(!app.sort.ascending, "the newest deletion first");
    let names = app.row_names();
    assert_eq!(names[..3], ["a.txt", "b.txt", "c.txt"]);
    assert_eq!(app.deleted_text(app.entry_named(&names[3])), "");
    app.sort_by(Column::Deleted);
    assert_eq!(app.row_names()[1..], ["c.txt", "b.txt", "a.txt"]);

    app.sort_by(Column::Original);
    let names = app.row_names();
    assert_eq!(names[1..], ["a.txt", "b.txt", "c.txt"], "home before work");
    let kept = app.sort;

    let folder = app.home.clone();
    app.go(&folder);
    app.finish_fixture_listing();
    assert_eq!(app.sort, Sort::default());
    assert_eq!(layout::active_columns(app), layout::COLUMNS);
    app.sort_by(Column::Modified);
    window.enter();
    assert_eq!(window.app.sort, kept, "what was chosen in Trash comes back");

    // An order by name belongs to every place again, and the date a folder is ordered by is the
    // date of deletion here.
    window.app.sort_by(Column::Name);
    let folder = window.app.home.clone();
    window.app.go(&folder);
    window.app.finish_fixture_listing();
    assert_eq!(window.app.sort.column, Column::Name);
    window.app.sort_by(Column::Modified);
    window.enter();
    assert_eq!(window.app.sort, Sort::new(Column::Deleted, false));
}
