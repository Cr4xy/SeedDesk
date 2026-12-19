use super::super::super::portal_test_support::publish_catalog;
use super::*;

#[test]
fn decoded_and_scaled_icon_cache_bounds_survive_new_rows_sizes_and_catalog_changes() {
    let catalog = program::hold_test_catalog();
    let root = tempfile::tempdir().unwrap();
    publish_catalog(&catalog, root.path());
    let mut cache = Cache::default();
    cache.fresh();
    let bitmap = Arc::new(seeddesk_core::icon::Bitmap {
        width: 128,
        height: 128,
        pixels: vec![[100, 20, 30, 255]; 128 * 128],
    });
    for index in 0..ENTRIES * 3 {
        let id = format!("row{index}");
        cache.insert((id.clone(), "icon".into()), Some(Arc::clone(&bitmap)));
        for size in [16, 24, 32, 48, 64, 128, u32::MAX] {
            let picture = cache.picture(&id, "icon", size).unwrap();
            assert!(picture.size <= 128 && picture.runs.len() <= MAX_PICTURE_ELEMENTS);
            assert!(cache.entries.len() <= ENTRIES && cache.order.len() <= ENTRIES);
            assert!(cache.scaled.len() <= SCALED && cache.scaled_order.len() <= SCALED);
        }
    }
    assert_eq!(cache.entries.len(), ENTRIES);
    assert!(cache.picture("row0", "icon", 24).is_none());
    cache.insert(("negative".into(), "icon".into()), None);
    assert!(cache
        .entries
        .contains_key(&("negative".into(), "icon".into())));
    publish_catalog(&catalog, root.path());
    cache.fresh();
    assert!(cache.entries.is_empty() && cache.scaled.is_empty());
}
