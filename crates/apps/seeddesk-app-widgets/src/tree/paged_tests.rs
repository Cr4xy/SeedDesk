use super::*;

fn tree(total: usize, page: usize) -> Tree<usize> {
    let mut tree = Tree::new(vec![Node::lazy(0, "Root")]).unwrap();
    tree.toggle(&0);
    tree.set_paged_children(&0, 42, total, page).unwrap();
    tree
}
fn page(request: &PageRequest<usize>) -> Vec<Node<usize>> {
    (request.start..request.start + request.count)
        .map(|i| Node::lazy(i + 1, format!("Child {i}")))
        .collect()
}
fn resident(tree: &Tree<usize>, parent: usize) -> usize {
    let Children::Paged(children) = &find(&tree.roots, &parent).unwrap().children else {
        panic!()
    };
    children.resident_count()
}

#[test]
fn logical_count_does_not_allocate_payload_or_indices() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    #[derive(Debug)]
    struct Counted {
        id: usize,
        live: Arc<AtomicUsize>,
    }
    impl Counted {
        fn new(id: usize, live: &Arc<AtomicUsize>) -> Self {
            live.fetch_add(1, Ordering::Relaxed);
            Self {
                id,
                live: live.clone(),
            }
        }
    }
    impl Clone for Counted {
        fn clone(&self) -> Self {
            Self::new(self.id, &self.live)
        }
    }
    impl Drop for Counted {
        fn drop(&mut self) {
            self.live.fetch_sub(1, Ordering::Relaxed);
        }
    }
    impl PartialEq for Counted {
        fn eq(&self, other: &Self) -> bool {
            self.id == other.id
        }
    }
    impl Eq for Counted {}
    impl Hash for Counted {
        fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
            self.id.hash(state);
        }
    }
    let live = Arc::new(AtomicUsize::new(0));
    let root = Counted::new(0, &live);
    let mut tree = Tree::new(vec![Node::lazy(root.clone(), "Root")]).unwrap();
    tree.toggle(&root);
    let total = 1_000_000_000;
    tree.set_paged_children(&root, 7, total, 16).unwrap();
    assert_eq!(tree.row_count(), total + 1);
    assert_eq!(tree.rows().len(), 1);
    for start in [0, 50_000, 250_000_000, total - 16, 0] {
        let request = tree.request_page(&root, start).unwrap();
        let nodes = (request.start..request.start + request.count)
            .map(|i| Node::lazy(Counted::new(i + 1, &live), "Child"))
            .collect();
        tree.complete_page(&request, Ok(nodes)).unwrap();
        assert!(live.load(Ordering::Relaxed) < 40);
        let rows = tree.visible_rows(start + 1..start + 9);
        assert_eq!(rows.len(), 8);
        assert!(rows.iter().all(|r| r.node.is_some()));
        assert_eq!(tree.row_count(), total + 1);
    }
    let style = Style {
        height: 32,
        ..Default::default()
    };
    let offset = tree.reveal_row(total, 0, 96, &style).unwrap();
    assert!(offset > i32::MAX as u64);
    let layout = tree
        .layout_window(Rect::new(0, 0, 200, 96), offset, &style)
        .unwrap();
    assert_eq!(layout.content, (total as u64 + 1) * 32);
    assert_eq!(layout.missing.len(), 3);
    assert!(layout.layout.rows.is_empty());
    assert!(layout.layout.at(10., 10.).is_none());
    assert!(live.load(Ordering::Relaxed) < 50);
}

#[test]
fn stale_pages_cancellation_failure_and_rebuilt_models_are_fenced() {
    let mut tree = tree(100, 8);
    let old = tree.request_page(&0, 0).unwrap();
    assert_eq!(tree.request_page(&0, 1), Some(old.clone()));
    tree.select_row(91);
    let current = tree.page_requests().pop().unwrap();
    assert!(!tree.complete_page(&old, Ok(page(&old))).unwrap());
    assert_eq!(tree.selected(), Some(&0));
    assert_eq!(tree.navigation_index(), Some(91));
    assert_eq!(tree.key(Key::Enter), Event::None);
    assert!(tree.cancel_page(&0));
    assert_eq!(tree.navigation_index(), Some(0));
    assert!(!tree.complete_page(&current, Ok(page(&current))).unwrap());
    tree.select_row(91);
    let failed = tree.page_requests().pop().unwrap();
    tree.complete_page(&failed, Err("Unavailable".into()))
        .unwrap();
    assert_eq!(tree.page_error(&0), Some("Unavailable"));
    assert_eq!(tree.navigation_index(), Some(0));
    let retry = tree.request_page(&0, 90).unwrap();
    assert_ne!(retry.request, failed.request);
    tree.set_paged_children(&0, 42, 100, 8).unwrap();
    assert!(!tree.complete_page(&retry, Ok(page(&retry))).unwrap());
    let fresh = tree.request_page(&0, 90).unwrap();
    assert_ne!(fresh.request, retry.request);
    let mut rebuilt = super::paged_tests::tree(100, 8);
    let other = rebuilt.request_page(&0, 90).unwrap();
    assert_ne!(fresh.request, other.request);
    assert!(!rebuilt.complete_page(&fresh, Ok(page(&fresh))).unwrap());
    assert_eq!(resident(&rebuilt, 0), 0);
}

#[test]
fn one_window_covers_visible_siblings_across_an_aligned_page_boundary() {
    let mut tree = tree(1000, 16);
    let aligned = tree.request_page(&0, 14).unwrap();
    tree.complete_page(&aligned, Ok(page(&aligned))).unwrap();
    assert!(tree
        .visible_rows(15..21)
        .iter()
        .any(|r| r.missing.is_some()));
    let window = tree.request_window(&0, 14).unwrap();
    assert_eq!((window.start, window.count), (14, 16));
    assert_eq!(tree.request_window(&0, 14), Some(window.clone()));
    tree.complete_page(&window, Ok(page(&window))).unwrap();
    assert!(tree.visible_rows(15..21).iter().all(|r| r.node.is_some()));
    assert_eq!(resident(&tree, 0), 16);
    assert_eq!(tree.row_count(), 1001);
}

#[test]
fn navigation_selection_and_reveal_survive_page_eviction() {
    let mut tree = tree(101, 8);
    assert_eq!(tree.key(Key::End), Event::None);
    let request = tree.page_requests().pop().unwrap();
    assert_eq!((request.start, request.count), (96, 5));
    assert_eq!(tree.selected(), Some(&0));
    tree.complete_page(&request, Ok(page(&request))).unwrap();
    assert_eq!(tree.selected(), Some(&101));
    assert_eq!(tree.key(Key::Enter), Event::Activated(101));
    let request = tree.request_page(&0, 0).unwrap();
    tree.complete_page(&request, Ok(page(&request))).unwrap();
    assert_eq!(tree.selected(), Some(&101));
    assert_eq!(tree.selected_index(), Some(101));
    assert!(tree.row_at(101).unwrap().node.is_none());
    assert_eq!(tree.key(Key::Enter), Event::None);
    assert_eq!(tree.selected(), Some(&101));
    assert_eq!(tree.navigation_index(), Some(101));
    tree.cancel_page(&0);
    let style = Style {
        height: 20,
        ..Default::default()
    };
    assert_eq!(tree.reveal_row(101, 0, 60, &style), Ok(1980));
    assert_eq!(tree.key(Key::Up), Event::None);
    assert_eq!(tree.navigation_index(), Some(100));
    assert_eq!(tree.key(Key::Up), Event::None);
    assert_eq!(tree.navigation_index(), Some(99));
    let request = tree.page_requests().pop().unwrap();
    tree.complete_page(&request, Ok(page(&request))).unwrap();
    assert_eq!(tree.selected(), Some(&99));
    assert_eq!(tree.toggle(&0), Event::Collapsed(0));
    assert_eq!(tree.selected(), Some(&0));
    assert_eq!(tree.row_count(), 1);
    assert_eq!(tree.toggle(&0), Event::Expanded(0));
    assert_eq!(tree.row_count(), 102);
    tree.select_row(11);
    let request = tree.page_requests().pop().unwrap();
    tree.toggle(&0);
    tree.complete_page(&request, Ok(page(&request))).unwrap();
    assert_eq!(tree.selected(), Some(&0));
    assert_eq!(tree.navigation_index(), Some(0));
}

#[test]
fn nested_open_branches_survive_eviction_and_outer_collapse() {
    let mut tree = tree(100, 4);
    let request = tree.request_page(&0, 8).unwrap();
    tree.complete_page(&request, Ok(page(&request))).unwrap();
    tree.toggle(&10);
    tree.set_paged_children(&10, 77, 1000, 4).unwrap();
    let request = tree.request_page(&10, 12).unwrap();
    let nodes = (0..request.count)
        .map(|i| Node::lazy(10_000 + request.start + i, "Nested"))
        .collect();
    tree.complete_page(&request, Ok(nodes)).unwrap();
    tree.toggle(&10_013);
    tree.complete(&10_013, Ok(vec![Node::leaf(20_000, "Deep")]))
        .unwrap();
    tree.select(&20_000);
    let selected_index = tree.selected_index().unwrap();
    let request = tree.request_page(&0, 80).unwrap();
    tree.complete_page(&request, Ok(page(&request))).unwrap();
    assert_eq!(tree.selected_index(), Some(selected_index));
    let request = tree.request_page(&10, 800).unwrap();
    let nodes = (0..request.count)
        .map(|i| Node::lazy(10_000 + request.start + i, "Nested"))
        .collect();
    tree.complete_page(&request, Ok(nodes)).unwrap();
    assert_eq!(tree.row_count(), 1102);
    assert_eq!(tree.selected_index(), Some(selected_index));
    assert_eq!(resident(&tree, 0), 5);
    assert_eq!(resident(&tree, 10), 5);
    tree.toggle(&10);
    assert_eq!(tree.selected(), Some(&10));
    assert_eq!(tree.row_count(), 101);
    let request = tree.request_page(&0, 40).unwrap();
    tree.complete_page(&request, Ok(page(&request))).unwrap();
    assert_eq!(resident(&tree, 0), 5);
    tree.toggle(&10);
    assert_eq!(
        tree.row_at(selected_index).unwrap().node.unwrap().id,
        20_000
    );
    assert_eq!(tree.row_count(), 1102);
}

#[test]
fn selecting_another_row_cancels_pending_and_wrong_identity_is_rejected() {
    let mut tree = tree(100, 4);
    tree.select_row(91);
    let request = tree.page_requests().pop().unwrap();
    assert!(!tree.select(&0));
    tree.complete_page(&request, Ok(page(&request))).unwrap();
    assert_eq!(tree.selected(), Some(&0));
    tree.select_row(91);
    let request = tree.request_page(&0, 0).unwrap();
    tree.complete_page(&request, Ok(page(&request))).unwrap();
    let request = tree.request_page(&0, 90).unwrap();
    let mut nodes = page(&request);
    nodes[90 - request.start].id = 500;
    assert!(tree.complete_page(&request, Ok(nodes)).is_err());
    assert_eq!(tree.selected(), Some(&91));
    let request = tree.request_page(&0, 8).unwrap();
    let mut nodes = page(&request);
    nodes[0].id = 91;
    assert!(tree.complete_page(&request, Ok(nodes)).is_err());
    assert_eq!(tree.selected_index(), Some(91));
}

#[test]
fn sparse_expansions_keep_exact_order_height_and_hit_testing() {
    let mut tree = tree(1_000_000, 4);
    let request = tree.request_page(&0, 8).unwrap();
    let mut nodes = page(&request);
    let mut grandchild = Node::leaf(2_000_000, "Two lines");
    grandchild.height = Some(45);
    nodes[1].children = Children::Loaded(vec![grandchild]);
    tree.complete_page(&request, Ok(nodes)).unwrap();
    assert_eq!(tree.toggle(&10), Event::Expanded(10));
    tree.select(&2_000_000);
    let request = tree.request_page(&0, 900_000).unwrap();
    tree.complete_page(&request, Ok(page(&request))).unwrap();
    assert_eq!(resident(&tree, 0), 5);
    assert_eq!(tree.row_count(), 1_000_002);
    assert_eq!(tree.row_at(10).unwrap().node.unwrap().id, 10);
    assert_eq!(tree.row_at(11).unwrap().node.unwrap().id, 2_000_000);
    assert_eq!(tree.row_at(12).unwrap().missing.unwrap().child_index, 10);
    assert_eq!(tree.selected_index(), Some(11));
    let style = Style {
        height: 20,
        indent: 10,
        ..Default::default()
    };
    assert_eq!(tree.content_height(&style), Ok(1_000_001 * 20 + 45));
    let layout = tree
        .layout_window(Rect::new(0, 0, 200, 85), 200, &style)
        .unwrap();
    assert_eq!(layout.indices, [10, 11]);
    assert_eq!(layout.layout.rows[1].area, Rect::new(0, 20, 200, 45));
    assert_eq!(layout.missing[0].index, 12);
    assert_eq!(layout.layout.at(100., 30.).unwrap().id, 2_000_000);
    assert!(layout.layout.at(100., 70.).is_none());
    let text = Text::new().unwrap();
    let mut pixels = vec![0; 200 * 85 * 4];
    tree.paint(
        &mut Canvas::new(&mut pixels, 200, 85, 1),
        &text,
        &layout.layout,
        &style,
        None,
        false,
    );
    crate::frame_png::keep(&pixels, 200, 85, 1);
    let pixel = |x: usize, y: usize| {
        u32::from_le_bytes(
            pixels[(y * 200 + x) * 4..(y * 200 + x) * 4 + 4]
                .try_into()
                .unwrap(),
        )
    };
    assert_eq!(pixel(1, 30), style.chosen);
    assert_eq!(pixel(1, 70), 0);
    assert_eq!(tree.key(Key::Left), Event::Selected(10));
    assert_eq!(tree.key(Key::Left), Event::Collapsed(10));
    let request = tree.request_page(&0, 0).unwrap();
    tree.complete_page(&request, Ok(page(&request))).unwrap();
    assert_eq!(resident(&tree, 0), 4);
    assert_eq!(tree.selected(), Some(&10));
    assert_eq!(tree.selected_index(), Some(10));
    assert_eq!(tree.row_count(), 1_000_001);
}

#[test]
fn invalid_pages_and_coordinate_overflow_are_explicit() {
    let mut tree = tree(100, 8);
    let request = tree.request_page(&0, 0).unwrap();
    assert!(tree.complete_page(&request, Ok(vec![])).is_err());
    let mut nodes = page(&request);
    nodes[0].height = Some(40);
    assert!(tree.complete_page(&request, Ok(nodes)).is_err());
    let mut nodes = page(&request);
    nodes[1].id = 0;
    assert!(tree.complete_page(&request, Ok(nodes)).is_err());
    assert_eq!(resident(&tree, 0), 0);
    tree.complete_page(&request, Ok(page(&request))).unwrap();
    assert!(!tree.set_detail(&1, None, Some(90)));
    assert!(tree.set_paged_children(&0, 9, usize::MAX, 8).is_err());
    assert_eq!(tree.row_count(), 101);
    assert!(tree
        .layout_window(Rect::new(0, i32::MAX, 100, 20), 0, &Style::default())
        .is_err());
    if usize::BITS == 64 {
        tree.set_paged_children(&0, 99, usize::MAX - 1, 8).unwrap();
        assert_eq!(tree.row_count(), usize::MAX);
        tree.select_row(usize::MAX - 2);
        let request = tree.page_requests().pop().unwrap();
        tree.complete_page(&request, Ok(page(&request))).unwrap();
        tree.select_row(usize::MAX - 12);
        assert_eq!(tree.selected_index(), Some(usize::MAX - 2));
        assert_eq!(tree.navigation_index(), Some(usize::MAX - 12));
        assert!(tree
            .content_height(&Style {
                height: i32::MAX,
                ..Default::default()
            })
            .is_err());
    }
}

#[test]
fn bounded_geometry_matches_ordinary_variable_height_layout() {
    let mut first = Node::branch(
        0,
        "Root",
        vec![Node::leaf(1, "Child"), Node::leaf(2, "Next")],
    );
    first.expanded = true;
    first.height = Some(35);
    let mut tree = Tree::new(vec![first, Node::leaf(3, "Last")]).unwrap();
    tree.set_detail(&1, Some("Detail".into()), Some(45));
    let style = Style {
        height: 20,
        ..Default::default()
    };
    let view = Rect::new(0, 0, 180, 60);
    for offset in [0, 12, 35, 80] {
        let old = tree.layout(view, offset, &style);
        let new = tree.layout_window(view, offset as u64, &style).unwrap();
        assert_eq!(new.content, old.content as u64);
        assert_eq!(
            new.layout.rows,
            old.rows
                .into_iter()
                .filter(|p| !p.visible.is_empty())
                .collect::<Vec<_>>()
        );
        assert!(new.missing.is_empty());
    }
    assert_eq!(tree.key(Key::Down), Event::Selected(1));
    assert_eq!(tree.key(Key::Down), Event::Selected(2));
    assert_eq!(tree.key(Key::Left), Event::Selected(0));
    assert_eq!(tree.key(Key::Left), Event::Collapsed(0));
    assert_eq!(tree.key(Key::End), Event::Selected(3));
}

#[test]
fn reordered_roots_preserve_evicted_selection_and_open_branch_models() {
    let mut tree = tree(1000, 4);
    let request = tree.request_page(&0, 8).unwrap();
    tree.complete_page(&request, Ok(page(&request))).unwrap();
    tree.toggle(&10);
    tree.complete(&10, Ok(vec![Node::leaf(2000, "Grandchild")]))
        .unwrap();
    let request = tree.request_page(&0, 88).unwrap();
    tree.complete_page(&request, Ok(page(&request))).unwrap();
    tree.select(&91);
    let request = tree.request_page(&0, 0).unwrap();
    tree.complete_page(&request, Ok(page(&request))).unwrap();
    assert!(tree
        .row_at(tree.selected_index().unwrap())
        .unwrap()
        .node
        .is_none());
    let index = tree.selected_index().unwrap();
    let in_flight = tree.request_window(&0, 500).unwrap();
    tree.set_roots(vec![
        Node::leaf(3000, "Discovered"),
        Node::lazy(0, "Renamed"),
    ])
    .unwrap();
    assert_eq!(tree.selected(), Some(&91));
    assert_eq!(tree.selected_index(), Some(index + 1));
    assert_eq!(tree.page_requests(), std::slice::from_ref(&in_flight));
    let root = find(&tree.roots, &0).unwrap();
    assert_eq!(root.label, "Renamed");
    let Children::Paged(model) = &root.children else {
        panic!()
    };
    assert_eq!(
        (model.model(), model.total(), model.resident_count()),
        (42, 1000, 5)
    );
    assert!(find(&tree.roots, &10).unwrap().expanded);
    assert!(tree
        .complete_page(&in_flight, Ok(page(&in_flight)))
        .unwrap());
    assert_eq!(tree.selected(), Some(&91));
    assert_eq!(tree.selected_index(), Some(index + 1));
    tree.select(&2000);
    assert_eq!(tree.key(Key::Left), Event::Selected(10));
}

#[test]
fn reordered_roots_remap_pending_navigation_and_removed_roots_fence_pages() {
    let mut tree = tree(100, 4);
    tree.select_row(91);
    let request = tree.page_requests().pop().unwrap();
    tree.set_roots(vec![Node::leaf(1000, "New"), Node::lazy(0, "Root")])
        .unwrap();
    assert_eq!(tree.selected(), Some(&0));
    assert_eq!(tree.selected_index(), Some(1));
    assert_eq!(tree.navigation_index(), Some(92));
    assert_eq!(tree.page_requests(), std::slice::from_ref(&request));
    assert!(tree.complete_page(&request, Ok(page(&request))).unwrap());
    assert_eq!(tree.selected(), Some(&91));
    assert_eq!(tree.selected_index(), Some(92));
    tree.select_row(32);
    let late = tree.page_requests().pop().unwrap();
    tree.set_roots(vec![Node::leaf(1000, "Only")]).unwrap();
    assert_eq!(tree.selected(), None);
    assert_eq!(tree.selected_index(), None);
    assert_eq!(tree.navigation_index(), None);
    assert!(tree.page_requests().is_empty());
    assert!(!tree.complete_page(&late, Ok(page(&late))).unwrap());
    assert_eq!(tree.key(Key::Down), Event::Selected(1000));
    tree.set_roots(vec![Node::lazy(0, "Returned"), Node::leaf(1000, "Only")])
        .unwrap();
    tree.set_paged_children(&0, late.model, 100, 4).unwrap();
    let fresh = tree.request_page(&0, late.start).unwrap();
    assert_ne!(fresh.request, late.request);
    assert!(!tree.complete_page(&late, Ok(page(&late))).unwrap());
    assert_eq!(tree.selected(), Some(&1000));
    assert_eq!(tree.selected_index(), Some(1));
}

#[test]
fn known_root_replacement_reindexes_selection_and_cancels_pending_navigation() {
    let mut tree = tree(100, 4);
    let request = tree.request_page(&0, 0).unwrap();
    tree.complete_page(&request, Ok(page(&request))).unwrap();
    tree.select(&2);
    tree.select_row(91);
    let request = tree.page_requests().pop().unwrap();
    assert!(tree
        .set_roots(vec![Node::lazy(0, "A"), Node::lazy(0, "B")])
        .is_err());
    assert_eq!(tree.selected(), Some(&2));
    assert_eq!(tree.selected_index(), Some(2));
    assert_eq!(tree.navigation_index(), Some(91));
    assert_eq!(tree.page_requests(), std::slice::from_ref(&request));
    let mut root = Node::branch(
        0,
        "Replacement",
        vec![
            Node::leaf(3, "First"),
            Node::leaf(1, "Second"),
            Node::leaf(2, "Selected"),
        ],
    );
    root.expanded = true;
    tree.set_roots(vec![root]).unwrap();
    assert_eq!(tree.selected(), Some(&2));
    assert_eq!(tree.selected_index(), Some(3));
    assert_eq!(tree.navigation_index(), Some(3));
    assert!(tree.page_requests().is_empty());
    assert!(!tree.complete_page(&request, Ok(page(&request))).unwrap());
    assert_eq!(tree.key(Key::Up), Event::Selected(1));
}

#[test]
fn root_count_overflow_rejection_preserves_selection_and_pending_request() {
    let mut tree = tree(usize::MAX - 2, 4);
    tree.select_row(usize::MAX - 2);
    let request = tree.page_requests().pop().unwrap();
    assert!(tree
        .set_roots(vec![
            Node::lazy(0, "Root"),
            Node::leaf(usize::MAX, "One"),
            Node::leaf(usize::MAX - 1, "Two")
        ])
        .is_err());
    assert_eq!(tree.row_count(), usize::MAX - 1);
    assert_eq!(tree.selected(), Some(&0));
    assert_eq!(tree.selected_index(), Some(0));
    assert_eq!(tree.navigation_index(), Some(usize::MAX - 2));
    assert_eq!(tree.page_requests(), [request]);
}
