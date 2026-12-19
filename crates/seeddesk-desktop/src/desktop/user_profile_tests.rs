use super::*;
use seeddesk_core::user_profile::Profile;

fn snapshot(uid: u32, name: &str, thumbnail: Option<Arc<Image>>) -> Snapshot {
    Snapshot {
        profile: Profile {
            uid,
            username: "seedtest".into(),
            real_name: name.into(),
            icon_file: "/account/picture.png".into(),
        },
        thumbnail,
        picture_error: None,
    }
}

fn thumbnail(pixel: [u8; 4]) -> Arc<Image> {
    Arc::new(Image {
        width: 1,
        height: 1,
        pixels: pixel.to_vec(),
    })
}

fn malformed_art() -> Arc<Image> {
    Arc::new(Image {
        width: 1,
        height: 1,
        pixels: vec![255],
    })
}

fn oversized_art() -> Arc<Image> {
    Arc::new(Image {
        width: MAX_PICTURE_EDGE + 1,
        height: 1,
        pixels: vec![255; (MAX_PICTURE_EDGE as usize + 1) * 4],
    })
}

fn accept_ok(
    held: &mut AccountPresentation,
    uid: u32,
    name: &str,
    art: Option<Arc<Image>>,
) -> bool {
    held.accept(1000, Ok(snapshot(uid, name, art)))
}

/// All mutable inputs belong to this test thread. Bundled text and an empty
/// catalog keep the real painters independent of host files and observers.
struct AccountSceneFixture {
    account: Option<AccountCache>,
    appearance: seeddesk_ui::appearance::Snapshot,
    menu_items: Option<MenuList>,
    menu_session: MenuSession,
    menu_open: bool,
    _catalog: program::TestCatalog,
}

impl AccountSceneFixture {
    fn new() -> Self {
        use seeddesk_ui::appearance::theme::{Face, Faces, Published, Theme};

        let held = Self {
            account: Some(ACCOUNT_PROFILE.with(|cache| cache.replace(AccountCache::default()))),
            appearance: seeddesk_ui::appearance::current(),
            menu_items: MENU_ITEMS.with(|items| items.take()),
            menu_session: MENU_SESSION.with(|session| session.replace(MenuSession::default())),
            menu_open: MENU_CATALOG_OPEN.with(|open| open.replace(false)),
            _catalog: program::hold_test_catalog(),
        };
        let mut theme = Theme::original();
        theme.typography.faces = Faces {
            interface: Face::DejavuSerif,
            heading: Face::DejavuSerif,
            display: Face::DejavuSerif,
            ..Faces::ORIGINAL
        };
        let mut appearance = seeddesk_ui::appearance::Snapshot::default();
        appearance.theme = Some(Arc::new(Published {
            accent: appearance.preferences.accent,
            theme,
        }));
        seeddesk_ui::appearance::adopt(appearance);
        held
    }

    fn accept(&self, reply: std::result::Result<Snapshot, Error>) {
        ACCOUNT_PROFILE.with(|cache| cache.borrow_mut().presentation.accept(1000, reply));
    }
}

impl Drop for AccountSceneFixture {
    fn drop(&mut self) {
        ACCOUNT_PROFILE.with(|cache| *cache.borrow_mut() = self.account.take().unwrap());
        seeddesk_ui::appearance::adopt(self.appearance.clone());
        MENU_ITEMS.with(|items| *items.borrow_mut() = self.menu_items.take());
        MENU_SESSION.with(|session| *session.borrow_mut() = self.menu_session.clone());
        MENU_CATALOG_OPEN.with(|open| open.set(self.menu_open));
    }
}

#[derive(Clone, Copy, Debug)]
enum AccountSurface {
    Start,
    Lock,
}

struct AccountRow {
    solids: Vec<SolidSceneElement>,
    pictures: Vec<PendingRasterSceneElement>,
    ink: Vec<SolidSceneElement>,
}

impl AccountSurface {
    fn paint(self, grid: OutputGrid, detail: SceneDetail) -> AccountRow {
        let (mut solids, mut rasters) = (Vec::new(), Vec::new());
        let mut scene = SceneLayers {
            solids: &mut solids,
            rasters: &mut rasters,
            images: detail.draws_labels_as_images(),
        };
        // These are the rows the real controls share, not another picture or
        // name placement algorithm. Only art wholly inside the row is sampled.
        let area = match self {
            Self::Start => {
                push_menu(
                    &mut scene,
                    grid,
                    ShellOutput::sized(grid.output),
                    Point { x: -1.0, y: -1.0 },
                    detail,
                );
                let layout = menu_layout(ShellOutput::sized(grid.output)).unwrap();
                layout
                    .account
                    .expect("the default menu leaves room for its account line")
            }
            Self::Lock => {
                push_lock_prompt(
                    scene.solids,
                    grid,
                    grid.output,
                    Lock::default(),
                    None,
                    scene.images,
                );
                push_lock_account_picture(&mut scene, grid, grid.output);
                let layout = lock_layout(grid.output).unwrap();
                Rect {
                    x: layout.field.x,
                    y: layout.keyboard.y,
                    width: layout.keyboard.x - layout.field.x,
                    height: layout.keyboard.height,
                }
            }
        };
        // The painter rounds each edge to this output's device grid. Sampling
        // against the unrounded logical box can exclude a fractional edge.
        let area = grid.device_rect(
            grid.device_x(area.x),
            grid.device_y(area.y),
            grid.device_x(area.right()) - grid.device_x(area.x),
            grid.device_y(area.bottom()) - grid.device_y(area.y),
        );
        let within = |rectangle: SceneRect| {
            rectangle.x >= area.x
                && rectangle.y >= area.y
                && rectangle.right() <= area.right()
                && rectangle.bottom() <= area.bottom()
        };
        let ink = solids
            .iter()
            .filter(|element| !element.pointer_opaque && within(element.rectangle))
            .cloned()
            .collect();
        let pictures = rasters
            .into_iter()
            .filter(|raster| within(raster.rectangle))
            .collect();
        AccountRow {
            solids,
            pictures,
            ink,
        }
    }
}

#[test]
fn account_pictures_and_names_share_scaled_start_and_lock_rows() {
    let fixture = AccountSceneFixture::new();
    let login = session_user();
    let art = Arc::new(Image {
        width: 64,
        height: 64,
        pixels: [200, 100, 50, 128].repeat(64 * 64),
    });
    for surface in [AccountSurface::Start, AccountSurface::Lock] {
        for scale_percent in [125, 200] {
            let grid = OutputGrid {
                output: Rect {
                    x: -901,
                    y: 173,
                    width: 1280,
                    height: 900,
                },
                scale_percent,
            };
            fixture.accept(Ok(snapshot(1000, "Ada", Some(Arc::clone(&art)))));
            assert_eq!(account_display_name(), "Ada");
            let row = surface.paint(grid, SceneDetail::IMAGES);
            assert_eq!(row.pictures.len(), 1, "{surface:?} at {scale_percent}%");
            let picture = &row.pictures[0];
            assert!(picture.rectangle.fits(grid.output));
            assert!(!picture.pointer_opaque);
            assert!((1..=MAX_PICTURE_EDGE).contains(&picture.image.width));
            assert_eq!(picture.image.width, picture.image.height);
            assert_eq!(
                picture.image.pixels.len(),
                (picture.image.width as usize).pow(2) * 4
            );
            assert!(picture
                .image
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| *pixel == [100, 50, 25, 128]));
            for extent in [picture.rectangle.width, picture.rectangle.height] {
                assert_eq!(
                    scene_device_pixel(i64::from(extent), scale_percent),
                    i64::from(picture.image.width)
                );
            }
            assert!(Arc::ptr_eq(
                &picture.image,
                &account_profile_picture(picture.image.width).unwrap()
            ));
            assert!(
                !row.ink.is_empty(),
                "{surface:?} must draw the account name"
            );
            assert!(row
                .ink
                .iter()
                .all(|ink| i64::from(ink.rectangle.x) > picture.rectangle.right()));
            let again = surface.paint(grid, SceneDetail::IMAGES);
            assert!(Arc::ptr_eq(&picture.image, &again.pictures[0].image));
            assert_eq!(row.ink, again.ink);

            fixture.accept(Ok(snapshot(1000, "Bo", Some(Arc::clone(&art)))));
            let renamed = surface.paint(grid, SceneDetail::IMAGES);
            assert_ne!(row.ink, renamed.ink);
            assert!(Arc::ptr_eq(&picture.image, &renamed.pictures[0].image));
            assert_eq!(session_user(), login);
        }
    }
}

#[test]
fn account_painters_clear_stale_art_and_keep_imageless_names_and_input() {
    let fixture = AccountSceneFixture::new();
    let login = session_user();
    let grid = OutputGrid {
        output: Rect {
            x: 1503,
            y: -207,
            width: 1280,
            height: 900,
        },
        scale_percent: 200,
    };
    for surface in [AccountSurface::Start, AccountSurface::Lock] {
        fixture.accept(Err(Error::Unavailable));
        let login_only = surface.paint(grid, SceneDetail::IMAGES);
        fixture.accept(Ok(snapshot(1000, "Ada", None)));
        let without_art = surface.paint(grid, SceneDetail::IMAGES);
        assert!(!without_art.ink.is_empty());
        assert!(without_art.pictures.is_empty());
        let imageless = surface.paint(grid, SceneDetail::FULL);

        fixture.accept(Ok(snapshot(1000, "Ada", Some(thumbnail([255; 4])))));
        let with_art = surface.paint(grid, SceneDetail::IMAGES);
        assert_eq!(with_art.pictures.len(), 1);
        let fallback = surface.paint(grid, SceneDetail::FULL);
        assert!(fallback.pictures.is_empty());
        assert_eq!(
            fallback.ink, without_art.ink,
            "{surface:?} must reclaim the picture's room"
        );
        assert_eq!(fallback.solids, imageless.solids);
        let blocking = |row: &AccountRow| {
            row.solids
                .iter()
                .filter(|solid| solid.pointer_opaque)
                .cloned()
                .collect::<Vec<_>>()
        };
        assert_eq!(
            blocking(&with_art),
            blocking(&without_art),
            "account art must not claim input"
        );

        for reply in [
            Ok(snapshot(1000, "Ada", None)),
            Ok(snapshot(1000, "Ada", Some(malformed_art()))),
            Ok(snapshot(1000, "Ada", Some(oversized_art()))),
            Ok(snapshot(1001, "Foreign account", Some(thumbnail([255; 4])))),
            Err(Error::Unavailable),
        ] {
            fixture.accept(Ok(snapshot(1000, "Ada", Some(thumbnail([255; 4])))));
            assert_eq!(surface.paint(grid, SceneDetail::IMAGES).pictures.len(), 1);
            let expected_name = if reply
                .as_ref()
                .is_ok_and(|snapshot| snapshot.profile.uid == 1000)
            {
                "Ada"
            } else {
                login
            };
            fixture.accept(reply);
            let cleared = surface.paint(grid, SceneDetail::IMAGES);
            assert!(cleared.pictures.is_empty());
            assert!(account_profile_picture(1).is_none());
            assert_eq!(account_display_name(), expected_name);
            let expected_ink = if expected_name == "Ada" {
                &without_art.ink
            } else {
                &login_only.ink
            };
            assert_eq!(&cleared.ink, expected_ink);
            assert_eq!(blocking(&cleared), blocking(&without_art));
            assert_eq!(session_user(), login);
        }
    }
}

#[test]
fn unavailable_or_foreign_accounts_restore_the_login_and_remove_the_picture() {
    let mut held = AccountPresentation::default();
    assert_eq!(held.display_name("seedtest"), "seedtest");
    assert!(accept_ok(
        &mut held,
        1000,
        "Ada Lovelace",
        Some(thumbnail([255; 4]))
    ));
    assert_eq!(held.display_name("seedtest"), "Ada Lovelace");
    assert!(held.picture(1).is_some());
    assert!(accept_ok(&mut held, 1001, "Another account", None));
    assert_eq!(held.display_name("seedtest"), "seedtest");
    assert!(held.picture(1).is_none());
    assert!(!held.accept(1000, Err(Error::Unavailable)));
    accept_ok(&mut held, 1000, "Ada Lovelace", None);
    assert!(held.accept(1000, Err(Error::Unavailable)));
    assert_eq!(held.display_name("seedtest"), "seedtest");
}

#[test]
fn account_changes_retire_cached_pictures_without_changing_the_login_identity() {
    let mut held = AccountPresentation::default();
    accept_ok(&mut held, 1000, "Ada", Some(thumbnail([200, 100, 50, 128])));
    let picture = held.picture(1).unwrap();
    assert_eq!(&*picture.pixels, &[100, 50, 25, 128]);
    assert!(Arc::ptr_eq(&picture, &held.picture(1).unwrap()));
    // A rename keeps unchanged pixels; a changed picture under the same file
    // name must carry different content and cannot reuse the renderer key.
    accept_ok(
        &mut held,
        1000,
        "Ada Lovelace",
        Some(thumbnail([200, 100, 50, 128])),
    );
    assert_eq!(held.display_name("seedtest"), "Ada Lovelace");
    assert!(Arc::ptr_eq(&picture, &held.picture(1).unwrap()));
    accept_ok(
        &mut held,
        1000,
        "Ada Lovelace",
        Some(thumbnail([0, 0, 255, 255])),
    );
    let changed = held.picture(1).unwrap();
    assert_ne!(picture.id, changed.id);
    assert_eq!(&*changed.pixels, &[0, 0, 255, 255]);
    accept_ok(&mut held, 1000, "", None);
    assert_eq!(held.display_name("seedtest"), "seedtest");
    assert!(held.picture(1).is_none());
}

#[test]
fn invalid_profile_art_does_not_hide_the_name_or_reuse_old_art() {
    let mut held = AccountPresentation::default();
    accept_ok(&mut held, 1000, "Ada", Some(thumbnail([255; 4])));
    assert!(held.picture(1).is_some());
    accept_ok(&mut held, 1000, "Grace Hopper", Some(malformed_art()));
    assert_eq!(held.display_name("seedtest"), "Grace Hopper");
    assert!(held.picture(1).is_none());
    accept_ok(&mut held, 1000, "Grace Hopper", Some(oversized_art()));
    assert!(held.picture(1).is_none());
    accept_ok(&mut held, 1000, "Grace Hopper", Some(thumbnail([255; 4])));
    assert!(held.picture(0).is_none());
    assert!(held.picture(MAX_PICTURE_EDGE + 1).is_none());
    assert!(held.picture(1).is_some());
}
