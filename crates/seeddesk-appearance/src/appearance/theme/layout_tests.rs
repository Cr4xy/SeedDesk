use super::layout::{
    ArtSide, BarLayout, BarSection, ShellLayout, Side, TitleAlign, TitleBarLayout, TitleButton,
};
use super::tests::{assert_err_contains, mutate_published};
use super::*;
use serde_json::json;

fn every_order<T: Copy>(all: [T; 3]) -> Vec<[T; 3]> {
    let mut orders = Vec::new();
    for a in all {
        for b in all {
            for c in all {
                orders.push([a, b, c]);
            }
        }
    }
    orders
}

fn is_permutation<T: PartialEq>(order: &[T; 3]) -> bool {
    order[0] != order[1] && order[1] != order[2] && order[0] != order[2]
}

fn laid_out(layout: ShellLayout) -> Theme {
    let mut theme = named("night-freight").expect("SeedDesk ships Night Freight");
    theme.layout = layout;
    theme
}

fn mirrored() -> ShellLayout {
    ShellLayout {
        title_bar: TitleBarLayout {
            buttons_side: Side::Left,
            button_order: [
                TitleButton::Close,
                TitleButton::Minimise,
                TitleButton::Maximise,
            ],
            title_align: TitleAlign::Center,
            art_side: ArtSide::Opposite,
        },
        bar: BarLayout {
            section_order: [
                BarSection::Status,
                BarSection::Windows,
                BarSection::Launcher,
            ],
        },
    }
}

#[test]
fn original_s_layout_is_the_default_and_left_out_of_theme_files() {
    assert_eq!(ShellLayout::default(), ShellLayout::ORIGINAL);
    assert!(ShellLayout::ORIGINAL.is_original());
    assert_eq!(
        serde_json::from_value::<ShellLayout>(json!({})).unwrap(),
        ShellLayout::ORIGINAL
    );
    assert_eq!(
        serde_json::to_value(ShellLayout::ORIGINAL).unwrap(),
        json!({})
    );
    for name in SHIPPED.iter().map(|shipped| shipped.name) {
        let theme = named(name).unwrap();
        assert!(theme.layout.is_original(), "{name}");
        let written = serde_json::to_value(&theme).unwrap();
        assert!(written.get("layout").is_none(), "{name}");
    }
    let mut original = Theme::original();
    original.layout = mirrored();
    assert_err_contains(original.validate(), &["arrangement"]);
}

#[test]
fn a_layout_is_written_down_and_read_back_whole() {
    let theme = laid_out(mirrored());
    theme.validate().expect("a drawable theme");
    let written = serde_json::to_value(&theme).unwrap();
    assert_eq!(
        written["layout"],
        json!({
            "title_bar": {
                "buttons_side": "left",
                "button_order": ["close", "minimise", "maximise"],
                "title_align": "center",
                "art_side": "opposite",
            },
            "bar": { "section_order": ["status", "windows", "launcher"] },
        })
    );
    let read: Theme = serde_json::from_value(written).unwrap();
    assert_eq!(read, theme);
    // A part left out is Original's.
    let partial: ShellLayout =
        serde_json::from_value(json!({ "title_bar": { "title_align": "right" } })).unwrap();
    assert_eq!(partial.title_bar.title_align, TitleAlign::Right);
    assert_eq!(partial.title_bar.button_order, TitleButton::ALL);
    assert_eq!(partial.bar, BarLayout::ORIGINAL);
    for unknown in [
        json!({ "title_bar": { "hidden": ["close"] } }),
        json!({ "bar": { "sections": [] } }),
        json!({ "dock": {} }),
        json!({ "title_bar": { "title_align": "justified" } }),
        json!({ "bar": { "section_order": ["launcher", "status"] } }),
    ] {
        assert!(
            serde_json::from_value::<ShellLayout>(unknown.clone()).is_err(),
            "{unknown}"
        );
    }
}

#[test]
fn every_button_and_every_section_stands_exactly_once() {
    let mut accepted = 0;
    for order in every_order(TitleButton::ALL) {
        let layout = ShellLayout {
            title_bar: TitleBarLayout {
                button_order: order,
                ..TitleBarLayout::ORIGINAL
            },
            ..ShellLayout::ORIGINAL
        };
        let theme = laid_out(layout);
        assert_eq!(
            theme.validate().is_ok(),
            is_permutation(&order),
            "{order:?}"
        );
        if !is_permutation(&order) {
            assert_err_contains(theme.validate(), &["minimise, maximise and close"]);
        }
        accepted += usize::from(is_permutation(&order));
    }
    assert_eq!(accepted, 6);
    accepted = 0;
    for order in every_order(BarSection::ALL) {
        let layout = ShellLayout {
            bar: BarLayout {
                section_order: order,
            },
            ..ShellLayout::ORIGINAL
        };
        let theme = laid_out(layout);
        assert_eq!(
            theme.validate().is_ok(),
            is_permutation(&order),
            "{order:?}"
        );
        if is_permutation(&order) {
            for (at, section) in order.iter().enumerate() {
                assert_eq!(layout.bar.position(*section), at);
            }
        } else {
            assert_err_contains(theme.validate(), &["launcher", "status"]);
        }
        accepted += usize::from(is_permutation(&order));
    }
    assert_eq!(accepted, 6);
}

#[test]
fn the_art_keeps_its_room_at_the_end_its_side_names() {
    for (buttons_side, art_side, at_left) in [
        (Side::Right, ArtSide::Buttons, false),
        (Side::Right, ArtSide::Opposite, true),
        (Side::Left, ArtSide::Buttons, true),
        (Side::Left, ArtSide::Opposite, false),
    ] {
        let layout = TitleBarLayout {
            buttons_side,
            art_side,
            ..TitleBarLayout::ORIGINAL
        };
        assert_eq!(
            layout.art_at_left(),
            at_left,
            "{buttons_side:?} {art_side:?}"
        );
    }
}

#[test]
fn a_published_layout_is_taken_whole_or_original_s_is_used() {
    let published = Published {
        accent: Accent::ORIGINAL,
        theme: laid_out(mirrored()),
    };
    assert_eq!(
        Published::read(&published.to_bytes().unwrap()).unwrap(),
        published
    );
    let read = |edit: &dyn Fn(&mut serde_json::Value)| {
        mutate_published(&published, |document| {
            edit(&mut document["theme"]["layout"])
        })
        .expect("the theme is still read")
        .theme
        .layout
    };
    // Any part this build cannot read, or that hides a button or a section, takes the whole layout
    // with it: what is left would mix two arrangements.
    for broken in [
        json!(["minimise", "minimise", "close"]),
        json!(["minimise", "close"]),
        json!(["minimise", "maximise", "shade"]),
    ] {
        let layout = read(&|layout| layout["title_bar"]["button_order"] = broken.clone());
        assert_eq!(layout, ShellLayout::ORIGINAL, "{broken}");
    }
    assert_eq!(
        read(&|layout| layout["bar"]["section_order"] = json!(["status", "status", "windows"])),
        ShellLayout::ORIGINAL
    );
    assert_eq!(
        read(&|layout| layout["title_bar"]["wobble"] = json!(true)),
        ShellLayout::ORIGINAL
    );
    assert_eq!(
        read(&|layout| layout["future"] = json!({ "anything": 1 })),
        ShellLayout::ORIGINAL
    );
    assert_eq!(read(&|layout| *layout = json!(7)), ShellLayout::ORIGINAL);
    // A document published without one has none, whatever this build's copy of the theme says.
    let without = mutate_published(&published, |document| {
        document["theme"]
            .as_object_mut()
            .expect("a theme")
            .remove("layout");
    })
    .unwrap();
    assert_eq!(without.theme.layout, ShellLayout::ORIGINAL);
}
