use super::{moved, navigation, scroll, Layout};
use crate::{field::Field, field_input::View, geom::Rect, test_harness::MONO_8_16};

fn view(field: &Field) -> View<'_> {
    View {
        field,
        text: &MONO_8_16,
        area: Rect::new(0, 0, 100, 32),
        size: 14.0,
    }
}

#[test]
fn taking_multiline_text_clears_cached_layout_scroll_and_navigation_state() {
    let mut field = Field::default().with_multiline();
    field.set("first\nsecond\nthird\nfourth\nfifth");
    field.place_caret(3, false);
    let target = navigation(&view(&field), 0xff54, Default::default()).unwrap();
    field.place_visual_caret(target, true);
    moved(&view(&field));
    let rows = Layout::new(&view(&field)).rows;
    assert!(scroll(&view(&field), 1000.0));
    let state = field.text_box.as_deref().unwrap();
    assert!(state.cache.borrow().is_some());
    assert!(state.followed.get().is_some());
    assert!(state.preferred_x.get().is_some());
    assert!(state.vertical_token.get().is_some());
    assert!(state.row_hint.get().is_some());
    assert!(state.scroll.get().pixels() > 0);

    assert_eq!(field.take_text(), "first\nsecond\nthird\nfourth\nfifth");

    let state = field.text_box.as_deref().unwrap();
    assert!(state.cache.borrow().is_none());
    assert_eq!(state.followed.get(), None);
    assert_eq!(state.preferred_x.get(), None);
    assert_eq!(state.vertical_token.get(), None);
    assert_eq!(state.row_hint.get(), None);
    assert_eq!(state.scroll.get().pixels(), 0);
    assert!(field.is_multiline(), "taking retains the editor mode");
    let empty = Layout::new(&view(&field));
    assert_eq!(empty.rows.len(), 1);
    assert_eq!(empty.rows[0], 0..0);
    assert_eq!(empty.offset, 0);
    assert!(!std::sync::Arc::ptr_eq(&rows, &empty.rows));
    assert!(field.insert("fresh\ntext"));
    assert_eq!(Layout::new(&view(&field)).rows.as_ref(), &[0..5, 6..10]);
}
