use super::*;
use crate::input::{ActionRegistry, Keymap};

fn frame() -> Frame {
    Frame::new(DispatchTree::new(
        Rc::new(RefCell::new(Keymap::default())),
        Rc::new(ActionRegistry::default()),
    ))
}

fn segment(entity: u64, x: f32) -> RetainedSceneSegment {
    RetainedSceneSegment::new(
        EntityId::from(entity),
        crate::bounds(
            crate::point(crate::px(x), crate::px(0.0)),
            crate::size(crate::px(10.0), crate::px(10.0)),
        ).scale(1.0),
        0..1,
    )
}

#[test]
fn repeated_entity_keeps_noncontiguous_segment_indices_and_union_bounds() {
    let mut frame = frame();
    frame.push_retained_scene_segment(segment(1, 0.0));
    frame.push_retained_scene_segment(segment(2, 10.0));
    frame.push_retained_scene_segment(segment(1, 20.0));
    let entry = &frame.retained_scene_index[&EntityId::from(1_u64)];
    assert_eq!(frame.retained_scene_segments.position(entry.first), Some(0));
    assert_eq!(frame.retained_scene_segments.position(entry.last), Some(2));
    assert_eq!(frame.retained_scene_segments.position(frame.retained_scene_segments[0].next_for_entity.unwrap()).unwrap(), 2);
    assert!(frame.retained_scene_segments[2].next_for_entity.is_none());
    assert_eq!(entry.len(), 2);
    assert_eq!(entry.positions(&frame.retained_scene_segments).collect::<Vec<_>>(), vec![0, 2]);
    assert_eq!(
        entry.bounds(&frame.retained_scene_segments),
        segment(1, 0.0).bounds.union(&segment(1, 20.0).bounds)
    );
    assert!(
        entry
            .segments(&frame.retained_scene_segments)
            .all(|segment| segment.entity_id == EntityId::from(1_u64))
    );
}

#[test]
fn swapping_and_clearing_scratch_preserves_committed_index() {
    let mut rendered = frame();
    let mut next = frame();
    next.push_retained_scene_segment(segment(1, 0.0));
    std::mem::swap(&mut rendered, &mut next);
    next.push_retained_scene_segment(segment(2, 10.0));
    next.clear_for_reuse(&rendered);
    assert!(next.retained_scene_segments.is_empty());
    assert!(next.retained_scene_index.is_empty());
    assert_eq!(rendered.retained_scene_segments.len(), 1);
    assert_eq!(rendered.retained_scene_index.len(), 1);
    rendered.clear();
    rendered.trim_retained_capacity_for_level(GpuiMemoryTrimLevel::Aggressive);
    assert_eq!(rendered.retained_scene_index.capacity(), 0);
}

#[test]
fn interleaved_fragments_keep_order_without_per_owner_allocations() {
    let mut frame = frame();
    for i in 0..65 {
        frame.push_retained_scene_segment(segment(1, i as f32));
        frame.push_retained_scene_segment(segment(2, i as f32));
    }
    frame.trim_retained_capacity_for_level(GpuiMemoryTrimLevel::Moderate);
    let entry = &frame.retained_scene_index[&EntityId::from(1_u64)];
    let mut fragments = entry.segments(&frame.retained_scene_segments);
    assert_eq!(fragments.len(), 65);
    for i in 0..65 {
        assert_eq!(fragments.next().unwrap().bounds, segment(1, i as f32).bounds);
        assert_eq!(fragments.len(), 64 - i);
    }
    assert!(fragments.next().is_none());
    assert_eq!(std::mem::size_of::<Option<RecordId>>(), 8);
    assert_eq!(std::mem::size_of::<Entry>(), 24);
}

#[test]
fn replayed_fragment_does_not_keep_source_link() {
    let mut source = frame();
    source.push_retained_scene_segment(segment(1, 0.0));
    source.push_retained_scene_segment(segment(2, 10.0));
    source.push_retained_scene_segment(segment(1, 20.0));
    let mut destination = frame();
    destination.push_retained_scene_segment(source.retained_scene_segments[0].clone());
    let entry = &destination.retained_scene_index[&EntityId::from(1_u64)];
    assert_eq!(entry.segments(&destination.retained_scene_segments).count(), 1);
    destination.push_retained_scene_segment(source.retained_scene_segments[2].clone());
    let entry = &destination.retained_scene_index[&EntityId::from(1_u64)];
    assert_eq!(entry.segments(&destination.retained_scene_segments).count(), 2);
}

#[test]
fn fragment_splice_relinks_interleaved_owners_and_retires_last_reader() {
    let mut old = frame();
    let mut replacement = frame();
    for (position, entity) in [1, 2, 1, 3, 1].into_iter().enumerate() {
        let mut fragment = segment(entity, position as f32);
        fragment.scene_span = FragmentSceneSpan::Fixture(position..position + 1);
        old.push_retained_scene_segment(fragment);
    }
    let mut fragment = segment(1, 10.);
    fragment.scene_span = FragmentSceneSpan::Fixture(0..1);
    replacement.push_retained_scene_segment(fragment);
    let mut fragment = segment(4, 11.);
    fragment.scene_span = FragmentSceneSpan::Fixture(1..2);
    replacement.push_retained_scene_segment(fragment);

    let plan = RecordSplicePlan::new(5, 2, &[(1..2, 0..2), (3..4, 0..0)]).unwrap();
    let candidate = SegmentSplice::prepare(&mut old, &replacement, &plan, &plan).unwrap();
    assert_eq!(old.retained_scene_index[&EntityId::from(1_u64)].len(), 3);
    assert_eq!(old.retained_scene_segments.position(old.retained_scene_segments[0].next_for_entity.unwrap()).unwrap(), 2);
    let retired = candidate.adopt(&mut old, &mut replacement);
    assert_eq!(retired.len(), 2);
    assert!(replacement.retained_scene_segments.is_empty());
    assert!(replacement.retained_scene_index.is_empty());
    assert!(!old.retained_scene_index.contains_key(&EntityId::from(2_u64)));
    assert!(!old.retained_scene_index.contains_key(&EntityId::from(3_u64)));
    let entry = &old.retained_scene_index[&EntityId::from(1_u64)];
    assert_eq!((old.retained_scene_segments.position(entry.first).unwrap(), old.retained_scene_segments.position(entry.last).unwrap(), entry.len()), (0, 4, 4));
    assert_eq!(
        entry.segments(&old.retained_scene_segments)
            .map(|fragment| fragment.scene_range(old.scene()).unwrap())
            .collect::<Vec<_>>(),
        vec![0..1, 1..2, 3..4, 4..5]
    );
    assert_eq!(old.retained_scene_index[&EntityId::from(4_u64)].single_position(&old.retained_scene_segments), Some(2));
    assert!(old.retained_scene_segments[4].next_for_entity.is_none());
}

#[test]
fn fragment_delta_preserves_stable_prefix_and_coordinate_only_links() {
    let mut old = frame();
    let mut replacement = frame();
    for (position, entity) in [9, 1, 2, 1, 8].into_iter().enumerate() {
        let mut fragment = segment(entity, position as f32);
        fragment.scene_span = FragmentSceneSpan::Fixture(position..position + 1);
        old.push_retained_scene_segment(fragment);
    }
    let mut fragment = segment(3, 10.);
    fragment.scene_span = FragmentSceneSpan::Fixture(0..1);
    replacement.push_retained_scene_segment(fragment);
    let fragments = RecordSplicePlan::new(5, 1, &[(2..3, 0..1)]).unwrap();
    let scene = RecordSplicePlan::new(5, 2, &[(2..3, 0..2)]).unwrap();
    let candidate = SegmentSplice::prepare(&mut old, &replacement, &fragments, &scene).unwrap();
    assert_eq!(candidate.affected.len(), 2);
    assert!(candidate.affected.contains(&EntityId::from(2_u64)));
    assert!(candidate.affected.contains(&EntityId::from(3_u64)));
    assert!(!candidate.index.contains_key(&EntityId::from(1_u64)));
    assert!(!candidate.index.contains_key(&EntityId::from(9_u64)));
    assert_eq!(candidate.links.len(), 1);
    let retired = candidate.adopt(&mut old, &mut replacement);
    assert_eq!(retired.len(), 1);
    let entry = &old.retained_scene_index[&EntityId::from(1_u64)];
    assert_eq!((old.retained_scene_segments.position(entry.first).unwrap(), old.retained_scene_segments.position(entry.last).unwrap(), entry.len()), (1, 3, 2));
    assert_eq!(old.retained_scene_segments.position(old.retained_scene_segments[1].next_for_entity.unwrap()).unwrap(), 3);
    assert_eq!(old.retained_scene_segments[3].scene_range(old.scene()).unwrap(), 4..5);
    assert_eq!(old.retained_scene_segments[4].scene_range(old.scene()).unwrap(), 5..6);
    assert!(!old.retained_scene_index.contains_key(&EntityId::from(2_u64)));
}

#[test]
fn nested_fragment_splice_requires_exact_enclosing_fragment_proof() {
    let mut old = frame();
    let mut replacement = frame();
    let mut leaf = segment(2, 0.);
    leaf.scene_span = FragmentSceneSpan::Fixture(1..2);
    old.push_retained_scene_segment(leaf);
    let mut parent = segment(1, 0.);
    parent.scene_span = FragmentSceneSpan::Fixture(0..3);
    old.push_retained_scene_segment(parent);
    let mut sibling = segment(1, 20.);
    sibling.scene_span = FragmentSceneSpan::Fixture(3..4);
    old.push_retained_scene_segment(sibling);

    let mut child = segment(3, 0.);
    child.scene_span = FragmentSceneSpan::Fixture(0..1);
    replacement.push_retained_scene_segment(child);
    let mut child = segment(4, 0.);
    child.scene_span = FragmentSceneSpan::Fixture(1..2);
    replacement.push_retained_scene_segment(child);

    let fragments = RecordSplicePlan::new(3, 2, &[(0..1, 0..2)]).unwrap();
    let scene = RecordSplicePlan::new(4, 2, &[(1..2, 0..2)]).unwrap();
    let damage = old.retained_scene_segments[1].bounds;
    assert!(SegmentSplice::prepare(&mut old, &replacement, &fragments, &scene).is_none());
    assert!(SegmentSplice::prepare_scoped(&mut old, &replacement, &fragments, &scene, &Scene::default(),
        &[(0, 0..1, damage)]).is_none(), "retired fragment cannot own the enclosing edit");
    assert!(SegmentSplice::prepare_scoped(&mut old, &replacement, &fragments, &scene, &Scene::default(),
        &[(2, 0..1, damage)]).is_none(), "a sibling of the same Entity is not the parent");
    let outside = old.retained_scene_segments[2].bounds;
    assert!(SegmentSplice::prepare_scoped(&mut old, &replacement, &fragments, &scene, &Scene::default(),
        &[(1, 0..1, outside)]).is_none(), "damage outside the parent requires fallback");
    let candidate = SegmentSplice::prepare_scoped(
        &mut old, &replacement, &fragments, &scene, &Scene::default(), &[(1, 0..1, damage)],
    ).unwrap();
    assert_eq!(old.retained_scene_segments[1].scene_range(old.scene()).unwrap(), 0..3);
    let retired = candidate.adopt(&mut old, &mut replacement);
    assert_eq!(retired.len(), 1);
    assert_eq!(old.retained_scene_segments[2].scene_range(old.scene()).unwrap(), 0..4);
    assert_eq!(old.retained_scene_segments[3].scene_range(old.scene()).unwrap(), 4..5);
    let entry = &old.retained_scene_index[&EntityId::from(1_u64)];
    assert_eq!((old.retained_scene_segments.position(entry.first).unwrap(), old.retained_scene_segments.position(entry.last).unwrap(), entry.len()), (2, 3, 2));
    assert!(!old.retained_scene_index.contains_key(&EntityId::from(2_u64)));
}

#[test]
fn affected_fragment_chains_merge_only_adopted_replacement_positions() {
    let mut old = frame();
    let mut replacement = frame();
    for (position, entity) in [9, 1, 2, 1, 8].into_iter().enumerate() {
        let mut item = segment(entity, position as f32);
        item.scene_span = FragmentSceneSpan::Fixture(position..position + 1);
        old.push_retained_scene_segment(item);
    }
    for (position, entity) in [1, 7, 1].into_iter().enumerate() {
        let mut item = segment(entity, position as f32);
        item.scene_span = FragmentSceneSpan::Fixture(position..position + 1);
        replacement.push_retained_scene_segment(item);
    }
    let plan = RecordSplicePlan::new(5, 3, &[(2..3, 0..1), (4..4, 2..3)]).unwrap();
    let candidate = SegmentSplice::prepare(&mut old, &replacement, &plan, &plan).unwrap();
    // The first page is cut, so even the stable prefix needs a new identity.
    assert!(candidate.affected.contains(&EntityId::from(9_u64)));
    assert!(!candidate.index.contains_key(&EntityId::from(7_u64)));
    let retired = candidate.adopt(&mut old, &mut replacement);
    assert_eq!(retired.len(), 2);
    let entry = &old.retained_scene_index[&EntityId::from(1_u64)];
    assert_eq!(entry.positions(&old.retained_scene_segments).collect::<Vec<_>>(), vec![1, 2, 3, 4]);
    assert_eq!(old.retained_scene_index[&EntityId::from(8_u64)].single_position(&old.retained_scene_segments), Some(5));
    assert!(!old.retained_scene_index.contains_key(&EntityId::from(7_u64)));
}

#[test]
fn complete_suffix_pages_keep_fragment_links_after_variable_splice() {
    let mut old = frame();
    let mut replacement = frame();
    for position in 0..128 {
        let entity = if position == 96 || position == 112 { 900 } else { position as u64 + 1 };
        let mut item = segment(entity, position as f32);
        item.scene_span = FragmentSceneSpan::Fixture(position..position + 1);
        old.push_retained_scene_segment(item);
    }
    for position in 0..2 {
        let mut item = segment(200 + position as u64, position as f32);
        item.scene_span = FragmentSceneSpan::Fixture(position..position + 1);
        replacement.push_retained_scene_segment(item);
    }
    let entity = EntityId::from(900_u64);
    let first = old.retained_scene_index[&entity].first;
    let last = old.retained_scene_index[&entity].last;
    let link = old.retained_scene_segments[96].next_for_entity;
    let plan = RecordSplicePlan::new(128, 2, &[(33..34, 0..2)]).unwrap();
    let candidate = SegmentSplice::prepare(&mut old, &replacement, &plan, &plan).unwrap();
    assert!(!candidate.affected.contains(&entity));
    assert!(!candidate.index.contains_key(&entity));
    assert!(candidate.affected.contains(&EntityId::from(40_u64)));
    let retired = candidate.adopt(&mut old, &mut replacement);
    assert_eq!(retired.len(), 1);
    let entry = &old.retained_scene_index[&entity];
    assert_eq!((entry.first, entry.last), (first, last));
    assert_eq!(old.retained_scene_segments[97].next_for_entity, link);
    assert_eq!(entry.positions(&old.retained_scene_segments).collect::<Vec<_>>(), vec![97, 113]);
    assert_eq!(entry.segments(&old.retained_scene_segments).map(|item| item.scene_range(old.scene()).unwrap())
        .collect::<Vec<_>>(), vec![97..98, 113..114]);
}

#[test]
fn actual_relative_fragments_keep_stable_spans_after_structural_shift() {
    use crate::{ContentMask, Quad};
    let mut old = frame();
    let mut replacement = frame();
    // Painter rejects empty clipped geometry. Keep real operations in
    // the pending builder so fragment capture also exercises pre-seal IDs.
    let bounds = crate::bounds(
        crate::point(crate::px(0.), crate::px(0.)),
        crate::size(crate::px(16.), crate::px(16.)),
    ).scale(1.);
    let quad = Quad { bounds, content_mask: ContentMask::new(bounds), ..Default::default() };
    for _ in 0..96 {
        old.painter.insert_primitive(quad);
    }
    for _ in 0..2 {
        replacement.painter.insert_primitive(quad);
    }
    assert_eq!(old.scene().paint_operations.len(), 96);
    assert_eq!(replacement.scene().paint_operations.len(), 2);
    for i in 0..96 {
        old.record_retained_scene_segment(EntityId::from(i as u64 + 1), Bounds::default(), i..i + 1);
    }
    for i in 0..2 {
        replacement.record_retained_scene_segment(EntityId::from(200_u64 + i as u64), Bounds::default(), i..i + 1);
    }
    old.painter.scene.paint_operations.finish();
    replacement.painter.scene.paint_operations.finish();
    let plan = RecordSplicePlan::new(96, 2, &[(33..34, 0..2)]).unwrap();
    let target = Scene::from_operations_fixture(
        old.scene().paint_operations.with_spliced_ranges(
            &replacement.scene().paint_operations, &[(33..34, 0..2)],
        ).unwrap(),
    );
    let stable = old.retained_scene_segments[80].scene_span.clone();
    let candidate = SegmentSplice::prepare_scoped(&mut old, &replacement, &plan, &plan, &target, &[]).unwrap();
    assert_eq!(candidate.spans.len(), 2, "only entering identities are reanchored");
    let _retired = candidate.adopt(&mut old, &mut replacement);
    assert!(old.retained_scene_segments[81].scene_span == stable);
    assert_eq!(old.retained_scene_segments[81].scene_range(&target), Some(81..82));
    assert_eq!(old.retained_scene_segments[33].scene_range(&target), Some(33..34));
}

#[test]
fn affected_long_fragment_chain_publishes_only_changed_successors() {
    let mut old = frame();
    let mut replacement = frame();
    const N: usize = 4096;
    let entity = EntityId::from(1_u64);
    for position in 0..N {
        let mut fragment = segment(1, position as f32);
        fragment.scene_span = FragmentSceneSpan::Fixture(position..position + 1);
        old.push_retained_scene_segment(fragment);
    }
    let cut = N / 2;
    let mut fragment = segment(1, 10.);
    fragment.scene_span = FragmentSceneSpan::Fixture(0..1);
    replacement.push_retained_scene_segment(fragment);
    let plan = RecordSplicePlan::new(N, 1, &[(cut..cut + 1, 0..1)]).unwrap();
    let candidate = SegmentSplice::prepare(&mut old, &replacement, &plan, &plan).unwrap();
    // Equal-length adoption reuses physical slots, but an entering
    // occurrence and its predecessor are conservatively re-registered.
    assert_eq!(candidate.retained_chain_visits, 0);
    assert_eq!(candidate.link_ranks, vec![(cut - 1, Some(cut)), (cut, Some(cut + 1))]);
    let retired = candidate.adopt(&mut old, &mut replacement);
    assert_eq!(retired.len(), 1);
    let entry = &old.retained_scene_index[&entity];
    assert_eq!(entry.len(), N);
    assert_eq!(entry.positions(&old.retained_scene_segments).collect::<Vec<_>>(), (0..N).collect::<Vec<_>>());
}

#[test]
fn fragment_tail_adoption_skips_the_entire_retained_entity_chain() {
    let mut old = frame();
    let mut replacement = frame();
    const N: usize = 4096;
    let entity = EntityId::from(1_u64);
    for position in 0..N {
        let mut fragment = segment(1, position as f32);
        fragment.scene_span = FragmentSceneSpan::Fixture(position..position + 1);
        old.push_retained_scene_segment(fragment);
    }
    for position in 0..2 {
        let mut fragment = segment(1, position as f32);
        fragment.scene_span = FragmentSceneSpan::Fixture(position..position + 1);
        replacement.push_retained_scene_segment(fragment);
    }
    let plan = RecordSplicePlan::new(N, 2, &[(N..N, 0..2)]).unwrap();
    let candidate = SegmentSplice::prepare(&mut old, &replacement, &plan, &plan).unwrap();
    assert_eq!(candidate.retained_chain_visits, 0);
    assert_eq!(candidate.link_ranks, vec![(N - 1, Some(N)), (N, Some(N + 1)), (N + 1, None)]);
    let retired = candidate.adopt(&mut old, &mut replacement);
    assert!(retired.is_empty());
    let entry = &old.retained_scene_index[&entity];
    assert_eq!(entry.len(), N + 2);
    assert_eq!(entry.positions(&old.retained_scene_segments).collect::<Vec<_>>(), (0..N + 2).collect::<Vec<_>>());
}

#[test]
fn contiguous_fragment_middle_edits_patch_only_cut_successors() {
    let mut old = frame();
    let mut replacement = frame();
    const N: usize = 4096;
    let entity = EntityId::from(1_u64);
    for position in 0..N {
        let mut fragment = segment(1, position as f32);
        fragment.scene_span = FragmentSceneSpan::Fixture(position..position + 1);
        old.push_retained_scene_segment(fragment);
    }
    for position in 0..3 {
        let mut fragment = segment(if position == 1 { 2 } else { 1 }, position as f32);
        fragment.scene_span = FragmentSceneSpan::Fixture(position..position + 1);
        replacement.push_retained_scene_segment(fragment);
    }
    let plan = RecordSplicePlan::new(N, 3, &[(33..34, 0..3), (2049..2052, 3..3)]).unwrap();
    let candidate = SegmentSplice::prepare(&mut old, &replacement, &plan, &plan).unwrap();
    assert_eq!(candidate.retained_chain_visits, 0);
    assert!(candidate.links.len() < 256);
    let retired = candidate.adopt(&mut old, &mut replacement);
    assert_eq!(retired.len(), 4);
    let entry = &old.retained_scene_index[&entity];
    let expected = (0..N-1).filter(|&rank| rank != 34).collect::<Vec<_>>();
    assert_eq!(entry.len(), expected.len());
    assert_eq!(entry.positions(&old.retained_scene_segments).collect::<Vec<_>>(), expected);
}

#[test]
fn local_interleaved_fragment_edit_skips_stable_owner_chains() {
    const N: usize = 4096;
    let mut old = frame();
    let mut replacement = frame();
    for rank in 0..N {
        let mut item = segment(1 + (rank % 2) as u64, rank as f32);
        item.scene_span = FragmentSceneSpan::Fixture(rank..rank + 1);
        old.push_retained_scene_segment(item);
    }
    let cut = N / 2;
    for (rank, entity) in [2, 1, 2].into_iter().enumerate() {
        let mut item = segment(entity, rank as f32);
        item.scene_span = FragmentSceneSpan::Fixture(rank..rank + 1);
        replacement.push_retained_scene_segment(item);
    }
    let plan = RecordSplicePlan::new(N, 3, &[(cut..cut + 1, 0..3)]).unwrap();
    let candidate = SegmentSplice::prepare(&mut old, &replacement, &plan, &plan).unwrap();
    assert_eq!(candidate.retained_chain_visits, 0);
    let retired = candidate.adopt(&mut old, &mut replacement);
    assert_eq!(retired.len(), 1);
    for entity in [1_u64, 2] {
        let owner = EntityId::from(entity);
        let expected: Vec<_> = old.retained_scene_segments.iter().enumerate()
            .filter_map(|(rank, segment)| (segment.entity_id == owner).then_some(rank)).collect();
        let entry = &old.retained_scene_index[&owner];
        assert_eq!(entry.len(), expected.len());
        assert_eq!(entry.positions(&old.retained_scene_segments).collect::<Vec<_>>(), expected);
    }
}

#[test]
fn distant_interleaved_edits_skip_stable_gap() {
    const N: usize = 4096;
    let mut old = frame();
    let mut replacement = frame();
    for rank in 0..N {
        let mut item = segment(1 + (rank % 2) as u64, rank as f32);
        item.scene_span = FragmentSceneSpan::Fixture(rank..rank + 1);
        old.push_retained_scene_segment(item);
    }
    for rank in 0..2 {
        let mut item = segment(1, rank as f32);
        item.scene_span = FragmentSceneSpan::Fixture(rank..rank + 1);
        replacement.push_retained_scene_segment(item);
    }
    let plan = RecordSplicePlan::new(N, 2, &[(100..101, 0..1), (3000..3001, 1..2)]).unwrap();
    let candidate = SegmentSplice::prepare(&mut old, &replacement, &plan, &plan).unwrap();
    assert_eq!(candidate.retained_chain_visits, 0);
    let mut changed: Vec<_> = candidate.link_ranks.iter().map(|&(rank, _)| rank).collect();
    changed.sort_unstable();
    assert_eq!(changed, [98, 100, 2998, 3000]);
    let retired = candidate.adopt(&mut old, &mut replacement);
    assert_eq!(retired.len(), 2);
    for entity in [1_u64, 2] {
        let owner = EntityId::from(entity);
        let expected: Vec<_> = ((entity as usize - 1)..N).step_by(2).collect();
        let entry = &old.retained_scene_index[&owner];
        assert_eq!(entry.len(), expected.len());
        assert_eq!(entry.positions(&old.retained_scene_segments).collect::<Vec<_>>(), expected);
    }
}

#[test]
fn interleaved_windows_with_one_shared_neighbor_publish_unique_links() {
    const N: usize = 4096;
    let mut old = frame();
    let mut replacement = frame();
    for rank in 0..N {
        let mut item = segment(1 + (rank % 2) as u64, rank as f32);
        item.scene_span = FragmentSceneSpan::Fixture(rank..rank + 1);
        old.push_retained_scene_segment(item);
    }
    for rank in 0..2 {
        let mut item = segment(1, rank as f32);
        item.scene_span = FragmentSceneSpan::Fixture(rank..rank + 1);
        replacement.push_retained_scene_segment(item);
    }
    let plan = RecordSplicePlan::new(N, 2, &[(100..101, 0..1), (104..105, 1..2)]).unwrap();
    let candidate = SegmentSplice::prepare(&mut old, &replacement, &plan, &plan).unwrap();
    assert_eq!(candidate.retained_chain_visits, 0);
    let mut changed: Vec<_> = candidate.link_ranks.iter().map(|&(rank, _)| rank).collect();
    changed.sort_unstable();
    assert_eq!(changed, [98, 100, 102, 104]);
    let _retired = candidate.adopt(&mut old, &mut replacement);
    let entry = &old.retained_scene_index[&EntityId::from(1_u64)];
    assert_eq!(entry.positions(&old.retained_scene_segments).collect::<Vec<_>>(),
        (0..N).step_by(2).collect::<Vec<_>>());
}

#[test]
fn fragment_change_windows_are_sorted_coalesced_and_bounded() {
    let mut change = FragmentChange {
        windows: Default::default(), old_changed: false, overflow: false,
    };
    for range in [100..101, 10..11, 11..12, 100..100, 50..50, 49..50] {
        change.touch(range, true);
    }
    assert_eq!(change.windows.as_slice(), &[10..12, 49..50, 100..101]);
    assert!(change.old_changed);
    for rank in (200..).step_by(10).take(LOCAL_WINDOW_LIMIT) {
        change.touch(rank..rank + 1, false);
    }
    assert!(change.overflow);
    assert!(change.windows.is_empty());
}

#[test]
fn disjoint_interleaved_variable_edits_share_stable_gap() {
    const N: usize = 4096;
    let mut old = frame();
    let mut replacement = frame();
    for rank in 0..N {
        let mut item = segment(1 + (rank % 2) as u64, rank as f32);
        item.scene_span = FragmentSceneSpan::Fixture(rank..rank + 1);
        old.push_retained_scene_segment(item);
    }
    for (rank, entity) in [2, 1, 2, 1].into_iter().enumerate() {
        let mut item = segment(entity, rank as f32);
        item.scene_span = FragmentSceneSpan::Fixture(rank..rank + 1);
        replacement.push_retained_scene_segment(item);
    }
    let plan = RecordSplicePlan::new(N, 4, &[(100..101, 0..3), (3000..3002, 3..4)]).unwrap();
    let candidate = SegmentSplice::prepare(&mut old, &replacement, &plan, &plan).unwrap();
    assert_eq!(candidate.retained_chain_visits, 0);
    let _retired = candidate.adopt(&mut old, &mut replacement);
    assert_eq!(old.retained_scene_segments.len(), N + 1);
    for entity in [1_u64, 2] {
        let owner = EntityId::from(entity);
        let expected: Vec<_> = old.retained_scene_segments.iter().enumerate()
            .filter_map(|(rank, segment)| (segment.entity_id == owner).then_some(rank)).collect();
        let entry = &old.retained_scene_index[&owner];
        assert_eq!(entry.len(), expected.len());
        assert_eq!(entry.positions(&old.retained_scene_segments).collect::<Vec<_>>(), expected);
    }
}

#[test]
fn interleaved_windows_without_stable_gap_fall_back_atomically() {
    const N: usize = 4096;
    let mut old = frame();
    let mut replacement = frame();
    for rank in 0..N {
        let mut item = segment(1 + (rank % 2) as u64, rank as f32);
        item.scene_span = FragmentSceneSpan::Fixture(rank..rank + 1);
        old.push_retained_scene_segment(item);
    }
    for rank in 0..2 {
        let mut item = segment(1, rank as f32);
        item.scene_span = FragmentSceneSpan::Fixture(rank..rank + 1);
        replacement.push_retained_scene_segment(item);
    }
    let plan = RecordSplicePlan::new(N, 2, &[(100..101, 0..1), (102..103, 1..2)]).unwrap();
    let candidate = SegmentSplice::prepare(&mut old, &replacement, &plan, &plan).unwrap();
    assert_eq!(candidate.retained_chain_visits, N / 2);
    let mut changed: Vec<_> = candidate.link_ranks.iter().map(|&(rank, _)| rank).collect();
    changed.sort_unstable();
    assert_eq!(changed, [98, 100, 102]);
    let _retired = candidate.adopt(&mut old, &mut replacement);
    let entry = &old.retained_scene_index[&EntityId::from(1_u64)];
    assert_eq!(entry.positions(&old.retained_scene_segments).collect::<Vec<_>>(),
        (0..N).step_by(2).collect::<Vec<_>>());
}
