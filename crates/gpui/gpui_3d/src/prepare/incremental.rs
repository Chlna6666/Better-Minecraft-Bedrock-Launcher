//! Rebuild changed root leaves; hierarchical, animated and LOD edits use the full walker.
use super::*;
use std::collections::HashSet;

impl PreparedScene {
    pub(super) fn candidate_slot(&self, logical: usize) -> usize {
        if self.candidate_order.is_empty() { logical } else { self.candidate_order[logical] }
    }

    /// The resident draw list is a stable partition, even while the camera
    /// moves. Move unchanged rows instead of cloning and dropping both Arcs
    /// of every draw for each small Section publication.
    pub(super) fn apply_draw_splices(&mut self) -> bool {
        let Some(delta) = &self.structural_delta else { return false };
        debug_assert_eq!(delta.previous_count, self.draws.len());
        let count = self.candidates.len();
        let blends = self.candidate_groups.iter().map(|g| g.blends as usize).sum::<usize>();
        let mut indices = std::mem::take(&mut self.next_visible_candidates);
        // The edit ranges are already partitioned into opaque and blended
        // runs. Only changed roots need the candidate -> draw translation.
        let mut groups = self.changed_asset_draws.iter()
            .map(|draw| self.candidate_group_index[&draw.node])
            .collect::<Vec<_>>();
        groups.sort_unstable();
        groups.dedup();
        indices.clear();
        for blend in [false, true] {
            for &group in &groups {
                let group = &self.candidate_groups[group];
                indices.extend((group.start..group.end).map(|i| self.candidate_slot(i)).filter(|&i| {
                    (self.candidates[i].material.alpha_mode == AlphaMode::Blend) == blend
                }));
            }
        }
        // A diagnostic whole-tail edit includes unchanged transparent roots.
        // Fall back to the full partition when the splice is not sparse.
        if indices.len() != delta.edits.iter().map(|edit| edit.new.len()).sum::<usize>() {
            indices.clear();
            for blend in [false, true] {
                indices.extend((0..count).map(|i| self.candidate_slot(i)).filter(|&i| {
                    (self.candidates[i].material.alpha_mode == AlphaMode::Blend) == blend
                }));
            }
            let mut cursor = 0;
            for edit in &delta.edits {
                indices.copy_within(edit.new.clone(), cursor);
                cursor += edit.new.len();
            }
        }
        // A single inserted prefix or a few tail edits can use bulk
        // memmoves. Bound their total cost; fragmented edits still merge
        // in one pass, never shifting the whole scene per changed root.
        let moved = delta.edits.iter()
            .filter(|edit| edit.old.len() != edit.new.len())
            .map(|edit| delta.previous_count - edit.old.end)
            .sum::<usize>();
        let mut inserted = indices.iter();
        if moved <= delta.previous_count + blends {
            self.draws.reserve(count.saturating_sub(self.draws.len()));
            for edit in &delta.edits {
                let start = edit.new.start;
                let replacement = inserted.by_ref().take(edit.new.len())
                    .map(|&i| self.candidates[i].clone());
                self.draws.splice(start..start + edit.old.len(), replacement);
            }
        } else {
            let next = &mut self.candidate_scratch;
            next.clear();
            next.reserve(count);
            let mut previous = self.draws.drain(..);
            let mut cursor = 0;
            for edit in &delta.edits {
                next.extend(previous.by_ref().take(edit.old.start - cursor));
                debug_assert_eq!(next.len(), edit.new.start);
                previous.by_ref().take(edit.old.len()).for_each(drop);
                next.extend(inserted.by_ref().take(edit.new.len()).map(|&i| self.candidates[i].clone()));
                cursor = edit.old.end;
            }
            next.extend(previous);
            std::mem::swap(&mut self.draws, next);
        }
        debug_assert_eq!(self.draws.len(), count);
        // A dirty CPU publication always invalidates visibility. The GPU
        // fast path never consults the previous CPU visibility list.
        self.next_visible_candidates = indices;
        self.gpu_candidates_dirty = false;
        self.resident_prefix_order = true;
        self.opaque_resident_order = blends == 0;
        self.resident_delta_draws = None;
        true
    }

    pub(crate) fn update_nodes(
        &mut self,
        previous: &Scene,
        scene: &Scene,
        nodes: &[NodeId],
        transform: Mat4,
    ) -> Option<usize> {
        let camera = self.camera?;
        self.resident_lights_changed = false;
        if nodes.is_empty() {
            self.changed_asset_draws.clear();
            self.structural_delta = None;
            self.resident_delta_draws = self.resident_prefix_order.then(Vec::new);
            return Some(0);
        }
        // Until all delta preconditions are established, an early-return
        // failure must never reuse an old resident GPU dirty-index list.
        self.resident_delta_draws = None;
        self.structural_delta = None;
        if nodes.iter().any(|&id| {
            scene.node(id).is_some_and(|node| {
                scene.parent(id).is_some()
                    || scene.children(id).is_some_and(|c| !c.is_empty())
                    || !node.lod.is_empty()
            })
        }) {
            return None;
        }
        // A removed light only exists in the previous snapshot. Preserve
        // full-walk order for the light buffer without rebuilding geometry
        // for every torch that arrives with a streamed section.
        let lights_changed = nodes.iter().any(|&id| {
            previous.node(id).is_some_and(|node| node.light.is_some())
                || scene.node(id).is_some_and(|node| node.light.is_some())
        });
        self.resident_lights_changed = lights_changed;
        if lights_changed {
            if scene.roots().len() != scene.len() {
                return None;
            }
            let light_at = |&id: &NodeId| {
                let node = scene.node(id)?;
                let light = node.light?;
                node.visible.then(|| transform_light(light, transform * node.transform.matrix()))
            };
            // Root traversal is reversed. Newly appended roots contribute
            // a prefix; an existing light edit or removal needs the full walk.
            if let Some(added) = scene.roots().strip_prefix(previous.roots())
                && nodes.iter().all(|&id| {
                    previous.node(id).is_none_or(|node| {
                        node.light.is_none() && scene.node(id).is_none_or(|node| node.light.is_none())
                    })
                })
            {
                let prefix = added.iter().rev().filter_map(light_at).collect::<Vec<_>>();
                self.lights.splice(..0, prefix);
            } else {
                self.lights.clear();
                self.lights.extend(scene.roots().iter().rev().filter_map(light_at));
            }
        }
        let changed = nodes.iter().copied().collect::<HashSet<_>>();
        let mut partial = Self::default();
        partial
            .walk_stack
            .extend(changed.iter().copied().map(|id| (id, transform, true)));
        // The bounded RenderJob traversal now takes a cancellation guard.
        // Incremental in-place Section updates are synchronous and must
        // complete; never publish a partially walked replacement.
        if !partial
            .walk_pending(scene, |_, node| node.transform, camera, || false)
            .ok()?
        {
            return None;
        }
        let mut replacements = std::collections::HashMap::<NodeId, Vec<PreparedDraw>>::new();
        for draw in partial.candidates.iter().cloned() {
            replacements.entry(draw.node).or_default().push(draw);
        }
        // Resolve only changed roots by stable NodeId index instead of
        // scanning all resident candidate groups. Sort the small delta by
        // its original position to retain the full walk's ordering.
        let mut groups = changed
            .iter()
            .filter_map(|&id| {
                let index = *self.candidate_group_index.get(&id)?;
                let group = self.candidate_groups.get(index)?;
                Some((index, group.start..group.end, id))
            })
            .collect::<Vec<_>>();
        groups.sort_unstable_by_key(|(index, _, _)| *index);
        let mut inserted = replacements.keys().copied().collect::<HashSet<_>>();
        for (_, _, id) in &groups {
            inserted.remove(id);
        }
        // Editor transforms and resource changes normally preserve the
        // number of mesh parts for each affected root. In this case every
        // surviving candidate retains its position; update only those
        // slices instead of moving the entire scene through a scratch Vec.
        // Use the partial walk's exact group bounds (not a union of part
        // bounds), so the result matches a complete scene traversal.
        let fixed_layout = inserted.is_empty()
            && groups.iter().all(|(_, range, id)| {
                replacements
                    .get(id)
                    .is_some_and(|draws| draws.len() == range.len())
                    && partial.candidate_group_index.contains_key(id)
            });
        let structural_ready = self.gpu_culling
            && self.resident_prefix_order
            && self.draws.len() == self.candidates.len();
        // Empty/hidden roots have no GPU rows. Preserve the blended tail's
        // resident order too. Camera updates still refresh its permutation.
        if structural_ready && groups.is_empty() && inserted.is_empty() {
            self.changed_asset_draws.clear();
            for id in &changed {
                self.occluders.remove(id);
            }
            self.occluders.extend(partial.occluders);
            self.resident_delta_draws = Some(Vec::new());
            return Some(changed.len());
        }
        // The direct dirty-slot path requires identical opaque draw identities.
        // Other resident replacements still have a proven opaque prefix and
        // can publish the same draw-space edits as insertions and removals.
        let stable_gpu_layout = fixed_layout
            && !lights_changed
            && structural_ready
            && self.opaque_resident_order
            && groups.iter().all(|(_, range, id)| {
                replacements.get(id).is_some_and(|draws| {
                    self.draws[range.clone()].iter().zip(draws).all(|(old, new)| {
                        old.node == new.node
                            && old.mesh.id() == new.mesh.id()
                            && old.part == new.part
                            && old.material.id() == new.material.id()
                            && old.material.alpha_mode != AlphaMode::Blend
                            && new.material.alpha_mode != AlphaMode::Blend
                    })
                })
            });
        let splice_replacements = fixed_layout
            && structural_ready
            && !groups.is_empty()
            && !stable_gpu_layout
            && {
                #[cfg(debug_assertions)]
                {
                    static DISABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
                    !*DISABLED.get_or_init(|| {
                        std::env::var_os("GPUI_3D_DISABLE_FIXED_LAYOUT_DELTA").is_some()
                    })
                }
                #[cfg(not(debug_assertions))]
                {
                    true
                }
            };
        if fixed_layout && !splice_replacements {
            let mut dirty = stable_gpu_layout
                .then(|| Vec::with_capacity(groups.iter().map(|(_, range, _)| range.len()).sum()));
            self.changed_asset_draws.clear();
            self.changed_asset_draws.extend(partial.candidates);
            for (index, range, id) in groups {
                let new_group = &partial.candidate_groups[partial.candidate_group_index[&id]];
                let mut group = new_group.clone();
                group.start = range.start;
                group.end = range.end;
                self.candidate_groups[index] = group;
                let replacement = replacements
                    .remove(&id)
                    .expect("equal-length group must retain its replacement");
                if let Some(dirty) = &mut dirty {
                    dirty.extend(range.clone());
                    self.draws[range.clone()].clone_from_slice(&replacement);
                }
                for (logical, draw) in range.zip(replacement) {
                    let slot = self.candidate_slot(logical);
                    self.candidates[slot] = draw;
                }
            }
            for id in &changed {
                self.occluders.remove(id);
            }
            self.occluders.extend(partial.occluders);
            if stable_gpu_layout {
                // apply_camera() sees an already-valid GPU opaque candidate
                // order and only refreshes camera uniforms; the changed
                // resident slots are published to SceneResources.
                self.resident_delta_draws = dirty;
            } else {
                self.visible_candidates.clear();
                self.gpu_candidates_dirty = true;
                self.opaque_resident_order = false;
                self.resident_prefix_order = false;
            }
            return Some(changed.len());
        }
        // New roots are visited first by the full walker. Streaming
        // publications interleave insertions, removals and fused-node
        // replacements, and removed slots are reused by Scene::insert, so
        // new roots are not necessarily a contiguous tail of Scene::roots().
        // Resolve inserted roots by their actual roots order instead of
        // requiring an uninterrupted reverse prefix.
        let mut prefix = Vec::new();
        let mut next_groups = Vec::with_capacity(self.candidate_groups.len() + inserted.len());
        let inserted_roots = scene
            .roots()
            .iter()
            .rev()
            .filter(|id| inserted.contains(id))
            .take(inserted.len())
            .copied()
            .collect::<Vec<_>>();
        for id in inserted_roots {
            if let Some(draws) = replacements.remove(&id) {
                if let Some(group) = candidate_group(&draws, prefix.len()) {
                    next_groups.push(group);
                }
                prefix.extend(draws);
                inserted.remove(&id);
            }
        }
        if !inserted.is_empty() {
            return None;
        }
        // Both partitions retain candidate order. Only native commands use
        // the camera-dependent blend permutation.
        let is_blended = |draw: &PreparedDraw| draw.material.alpha_mode == AlphaMode::Blend;
        let prefix_blends = prefix.iter().filter(|draw| is_blended(draw)).count();
        let prefix_opaques = prefix.len() - prefix_blends;
        let mut draw_edits = Vec::<StructuralDrawEdit>::with_capacity(groups.len() + 2);
        let mut blend_edits = Vec::<StructuralDrawEdit>::new();
        if prefix_opaques != 0 {
            draw_edits.push(StructuralDrawEdit {
                old: 0..0,
                new: 0..prefix_opaques,
            });
        }
        if structural_ready && prefix_blends != 0 {
            blend_edits.push(StructuralDrawEdit {
                old: 0..0,
                new: 0..prefix_blends,
            });
        }
        // Blends among candidates before the current group on each side.
        let mut old_blends = 0usize;
        let mut new_blends = prefix_blends;
        let mut next_start = prefix.len();
        let mut changed_groups = groups.iter().peekable();
        for (index, group) in self.candidate_groups.iter().enumerate() {
            if changed_groups
                .peek()
                .is_some_and(|(changed_index, _, _)| *changed_index == index)
            {
                let (_, old_range, id) = changed_groups.next()?;
                let new_start = next_start;
                let mut replacement_blends = 0usize;
                if let Some(draws) = replacements.get(id) {
                    replacement_blends = draws.iter().filter(|draw| is_blended(draw)).count();
                    if let Some(next) = candidate_group(draws, next_start) {
                        next_start = next.end;
                        next_groups.push(next);
                    }
                }
                let old_opaques = old_range.len() - group.blends as usize;
                let new_opaques = (next_start - new_start) - replacement_blends;
                if structural_ready && (old_opaques > 0 || new_opaques > 0) {
                    draw_edits.push(StructuralDrawEdit {
                        old: (old_range.start - old_blends)
                            ..(old_range.start - old_blends + old_opaques),
                        new: (new_start - new_blends)..(new_start - new_blends + new_opaques),
                    });
                }
                if structural_ready && (group.blends != 0 || replacement_blends != 0) {
                    blend_edits.push(StructuralDrawEdit {
                        old: old_blends..old_blends + group.blends as usize,
                        new: new_blends..new_blends + replacement_blends,
                    });
                }
                old_blends += group.blends as usize;
                new_blends += replacement_blends;
            } else {
                let mut next = group.clone();
                next.end = next_start + group.end - group.start;
                next.start = next_start;
                next_start = next.end;
                next_groups.push(next);
                old_blends += group.blends as usize;
                new_blends += group.blends as usize;
            }
        }
        if structural_ready {
            let old_opaque_len = self.candidates.len() - old_blends;
            let new_opaque_len = next_start - new_blends;
            #[cfg(debug_assertions)]
            let whole_tail = {
                static DISABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
                *DISABLED.get_or_init(|| std::env::var_os("GPUI_3D_DISABLE_SPARSE_BLEND_DELTA").is_some())
            };
            #[cfg(not(debug_assertions))]
            let whole_tail = false;
            if whole_tail && (old_blends != 0 || new_blends != 0) {
                draw_edits.push(StructuralDrawEdit {
                    old: old_opaque_len..self.draws.len(),
                    new: new_opaque_len..next_start,
                });
            } else {
                draw_edits.extend(blend_edits.into_iter().map(|edit| StructuralDrawEdit {
                    old: edit.old.start + old_opaque_len..edit.old.end + old_opaque_len,
                    new: edit.new.start + new_opaque_len..edit.new.end + new_opaque_len,
                }));
            }
        }
        self.changed_asset_draws.clear();
        self.changed_asset_draws.extend(partial.candidates);
        if fixed_layout {
            for (_, range, id) in groups {
                for (logical, draw) in range.zip(replacements.remove(&id).unwrap()) {
                    let slot = self.candidate_slot(logical);
                    self.candidates[slot] = draw;
                }
            }
        } else {
            // Rebuild only the permutation. Recycle removed slots before
            // growing the dense array; a shrinking tail moves at most one
            // retained record per unfilled hole. Never retain stale Arcs.
            if self.candidate_order.is_empty() {
                self.candidate_order.extend(0..self.candidates.len());
            }
            let mut free = Vec::new();
            for (_, range, _) in &groups {
                free.extend_from_slice(&self.candidate_order[range.clone()]);
            }
            let mut order = std::mem::take(&mut self.next_visible_candidates);
            order.clear();
            order.reserve(next_start);
            let mut place = |draw| {
                if let Some(slot) = free.pop() {
                    self.candidates[slot] = draw;
                    slot
                } else {
                    self.candidates.push(draw);
                    self.candidates.len() - 1
                }
            };
            order.extend(prefix.into_iter().map(&mut place));
            let mut cursor = 0;
            for (_, range, id) in groups {
                order.extend_from_slice(&self.candidate_order[cursor..range.start]);
                if let Some(draws) = replacements.remove(&id) {
                    order.extend(draws.into_iter().map(&mut place));
                }
                cursor = range.end;
            }
            order.extend_from_slice(&self.candidate_order[cursor..]);
            debug_assert_eq!(order.len(), next_start);
            if !free.is_empty() {
                let mut holes = free.into_iter().filter(|&slot| slot < next_start);
                for slot in order.iter_mut().filter(|slot| **slot >= next_start) {
                    let hole = holes.next().expect("a retained tail row needs a free slot");
                    self.candidates.swap(hole, *slot);
                    *slot = hole;
                }
                debug_assert!(holes.next().is_none());
                self.candidates.truncate(next_start);
            }
            self.next_visible_candidates = std::mem::replace(&mut self.candidate_order, order);
            self.candidate_group_index.clear();
            for (index, group) in next_groups.iter().enumerate() {
                self.candidate_group_index.insert(group.node, index);
            }
        }
        for id in &changed {
            self.occluders.remove(id);
        }
        self.occluders.extend(partial.occluders);
        self.candidate_groups = next_groups;
        self.visible_candidates.clear();
        self.gpu_candidates_dirty = true;
        self.opaque_resident_order = false;
        self.resident_prefix_order = false;
        if structural_ready && !draw_edits.is_empty() {
            self.structural_delta = Some(StructuralDrawDelta {
                previous_count: self.draws.len(),
                edits: draw_edits,
            });
        }
        Some(changed.len())
    }
}

fn candidate_group(draws: &[PreparedDraw], start: usize) -> Option<CandidateGroup> {
    let first = draws.first()?;
    let mut bounds = first.bounds;
    let mut blends = u32::from(first.material.alpha_mode == AlphaMode::Blend);
    for draw in &draws[1..] {
        bounds.min = bounds.min.min(draw.bounds.min);
        bounds.max = bounds.max.max(draw.bounds.max);
        blends += u32::from(draw.material.alpha_mode == AlphaMode::Blend);
    }
    Some(CandidateGroup {
        node: first.node,
        start,
        end: start + draws.len(),
        blends,
        bounds,
        culling_origin: first.culling_origin,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Transform;

    #[test]
    fn streamed_root_lights_match_full_walk_after_slot_reuse() {
        let camera = Camera::perspective(
            Vec3::new(0., 0., 30.), Vec3::ZERO, Vec3::Y, 1., 0.1, 100.,
        );
        let emitter = |intensity| Node::new().with_light(Light::Point {
            position: Vec3::X, color: [1.; 3], intensity, range: 12.,
        });
        let mut scene = Scene::new();
        let old = scene.insert(None, emitter(1.)).unwrap();
        let retained = scene.insert(None, emitter(2.)).unwrap();
        let mesh = Arc::new(Mesh::cube());
        scene.insert(None, Node::new().with_mesh(mesh.clone())).unwrap();
        let mut prepared = PreparedScene::new(&scene, camera, 1.).unwrap();
        prepared.set_gpu_culling(true);
        prepared.update_camera(camera, 1.).unwrap();
        let mut next = scene.fork();
        next.remove(old).unwrap();
        next.node_mut(retained).unwrap().transform.translation.x = 3.;
        next.insert(None, emitter(4.)).unwrap();
        next.insert(None, Node::new().with_mesh(mesh)).unwrap();
        let changes = next.changed_nodes(&scene).unwrap();
        assert!(prepared.update_nodes(&scene, &next, &changes, Mat4::IDENTITY).is_some());
        prepared.update_camera(camera, 1.).unwrap();
        assert_eq!(prepared.lights, PreparedScene::new(&next, camera, 1.).unwrap().lights);
        assert!(prepared.structural_draw_delta().is_some());

        let mut hidden = next.fork();
        hidden.set_visible(retained, false);
        let changes = hidden.changed_nodes(&next).unwrap();
        assert!(prepared.update_nodes(&next, &hidden, &changes, Mat4::IDENTITY).is_some());
        prepared.update_camera(camera, 1.).unwrap();
        assert_eq!(prepared.lights, PreparedScene::new(&hidden, camera, 1.).unwrap().lights);
        assert!(prepared.resident_lights_changed);
        assert_eq!(prepared.resident_delta_draws(), Some([].as_slice()));

        let mut appended = hidden.fork();
        appended.insert(None, emitter(7.)).unwrap();
        appended.insert(None, emitter(8.)).unwrap();
        let changes = appended.changed_nodes(&hidden).unwrap();
        prepared.update_nodes(&hidden, &appended, &changes, Mat4::IDENTITY).unwrap();
        prepared.update_camera(camera, 1.).unwrap();
        assert_eq!(prepared.lights, PreparedScene::new(&appended, camera, 1.).unwrap().lights);
    }

    #[test]
    fn exact_opaque_section_delta_keeps_gpu_logical_slot_indices() {
        let camera =
            Camera::perspective(Vec3::new(0., 0., 30.), Vec3::ZERO, Vec3::Y, 1., 0.1, 100.);
        let mut scene = Scene::new();
        let mesh = Arc::new(Mesh::cube());
        let ids = (0..64)
            .map(|_| {
                scene
                    .insert(None, Node::new().with_mesh(mesh.clone()))
                    .unwrap()
            })
            .collect::<Vec<_>>();
        let mut prepared = PreparedScene::new(&scene, camera, 1.).unwrap();
        assert!(prepared.set_gpu_culling(true));
        prepared.update_camera(camera, 1.).unwrap();
        assert!(prepared.opaque_resident_order);
        let mut next = scene.fork();
        next.node_mut(ids[13]).unwrap().transform.translation.x = 2.;
        next.node_mut(ids[38]).unwrap().transform.translation.z = -1.;
        let changed = next.changed_nodes(&scene).unwrap();
        assert_eq!(
            prepared.update_nodes(&scene, &next, changed.as_ref(), Mat4::IDENTITY),
            Some(2)
        );
        let dirty = prepared.resident_delta_draws().unwrap().to_vec();
        assert_eq!(dirty.len(), 2);
        assert!(
            dirty
                .iter()
                .all(|&index| changed.contains(&prepared.draws[index].node))
        );
        prepared.update_camera(camera, 1.).unwrap();
        assert_eq!(prepared.resident_delta_draws().unwrap(), dirty.as_slice());
        let full = PreparedScene::new(&next, camera, 1.).unwrap();
        assert_eq!(
            prepared
                .draws
                .iter()
                .map(|draw| (draw.node, draw.bounds, draw.world))
                .collect::<Vec<_>>(),
            full.draws
                .iter()
                .map(|draw| (draw.node, draw.bounds, draw.world))
                .collect::<Vec<_>>(),
        );
    }

    #[test]
    fn unchanged_part_count_updates_only_affected_candidate_storage() {
        let camera =
            Camera::perspective(Vec3::new(0., 0., 30.), Vec3::ZERO, Vec3::Y, 1., 0.1, 100.);
        let mut scene = Scene::new();
        let mesh = Arc::new(Mesh::cube());
        let ids = (0..256)
            .map(|_| {
                scene
                    .insert(None, Node::new().with_mesh(mesh.clone()))
                    .unwrap()
            })
            .collect::<Vec<_>>();
        let mut prepared = PreparedScene::new(&scene, camera, 1.).unwrap();
        let before = prepared.candidates.as_ptr();
        let unaffected = prepared.candidates[17].clone();
        let mut edited = scene.fork();
        edited.node_mut(ids[88]).unwrap().transform.translation.x = 3.5;
        let changed = edited.changed_nodes(&scene).unwrap();
        assert_eq!(
            prepared.update_nodes(&scene, &edited, changed.as_ref(), Mat4::IDENTITY),
            Some(1)
        );
        assert_eq!(
            prepared.candidates.as_ptr(),
            before,
            "same-size Section Delta must reuse the existing candidate storage"
        );
        assert_eq!(prepared.candidates[17].node, unaffected.node);
        assert_eq!(prepared.candidates[17].world, unaffected.world);
        assert_eq!(
            prepared.candidate_group_index.len(),
            prepared.candidate_groups.len()
        );
        prepared.update_camera(camera, 1.).unwrap();
        let full = PreparedScene::new(&edited, camera, 1.).unwrap();
        assert_eq!(
            prepared
                .candidate_groups
                .iter()
                .map(|group| (group.start, group.end, group.bounds))
                .collect::<Vec<_>>(),
            full.candidate_groups
                .iter()
                .map(|group| (group.start, group.end, group.bounds))
                .collect::<Vec<_>>(),
        );
        assert_eq!(
            prepared
                .draws
                .iter()
                .map(|draw| (draw.node, draw.world))
                .collect::<Vec<_>>(),
            full.draws
                .iter()
                .map(|draw| (draw.node, draw.world))
                .collect::<Vec<_>>(),
        );
    }

    #[test]
    fn many_changed_sections_match_a_full_walk_without_repeated_splicing() {
        let camera =
            Camera::perspective(Vec3::new(0., 0., 10.), Vec3::ZERO, Vec3::Y, 1., 0.1, 100.);
        let mut scene = Scene::new();
        let mesh = Arc::new(Mesh::cube());
        let ids = (0..512)
            .map(|_| {
                scene
                    .insert(None, Node::new().with_mesh(mesh.clone()))
                    .unwrap()
            })
            .collect::<Vec<_>>();
        let mut prepared = PreparedScene::new(&scene, camera, 1.).unwrap();
        let step = 0;
        {
            let mut next = scene.fork();
            for index in (step..512).step_by(7) {
                if index % 5 == 0 {
                    next.remove(ids[index]).unwrap();
                } else {
                    next.node_mut(ids[index]).unwrap().transform.translation.x = step as f32 + 1.;
                }
            }
            let changes = next.changed_nodes(&scene).unwrap();
            assert!(changes.len() > 50);
            assert_eq!(
                prepared.update_nodes(&scene, &next, changes.as_ref(), Mat4::IDENTITY),
                Some(changes.len())
            );
            prepared.update_camera(camera, 1.).unwrap();
            let full = PreparedScene::new(&next, camera, 1.).unwrap();
            assert_eq!(
                (0..prepared.candidates.len())
                    .map(|i| prepared.candidates[prepared.candidate_slot(i)].node)
                    .collect::<Vec<_>>(),
                full.candidates
                    .iter()
                    .map(|draw| draw.node)
                    .collect::<Vec<_>>(),
            );
            assert_eq!(
                prepared
                    .candidate_groups
                    .iter()
                    .map(|group| (group.start, group.end, group.bounds))
                    .collect::<Vec<_>>(),
                full.candidate_groups
                    .iter()
                    .map(|group| (group.start, group.end, group.bounds))
                    .collect::<Vec<_>>(),
            );
            assert_eq!(prepared.draws.len(), full.draws.len());
            // Removing earlier logical groups must not move retained rows.
            assert_eq!(prepared.candidates[100].node, ids[411]);
            assert_eq!(prepared.candidates.len(), full.candidates.len());
            let mut slots = prepared.candidate_order.clone();
            slots.sort_unstable();
            assert_eq!(slots, (0..full.candidates.len()).collect::<Vec<_>>());
            assert!(
                prepared
                    .changed_asset_draws
                    .iter()
                    .all(|draw| changes.contains(&draw.node))
            );
            assert!(prepared.changed_asset_draws.len() < full.candidates.len());
        }
    }

    #[test]
    fn candidate_group_index_survives_remove_insert_then_followup_edit() {
        let camera =
            Camera::perspective(Vec3::new(0., 0., 25.), Vec3::ZERO, Vec3::Y, 1., 0.1, 100.);
        let mut scene = Scene::new();
        let mesh = Arc::new(Mesh::cube());
        let ids = (0..128)
            .map(|_| {
                scene
                    .insert(None, Node::new().with_mesh(mesh.clone()))
                    .unwrap()
            })
            .collect::<Vec<_>>();
        let mut prepared = PreparedScene::new(&scene, camera, 1.).unwrap();

        let mut inserted = scene.fork();
        inserted.remove(ids[6]).unwrap();
        inserted.remove(ids[33]).unwrap();
        inserted
            .insert(None, Node::new().with_mesh(mesh.clone()))
            .unwrap();
        let delta = inserted.changed_nodes(&scene).unwrap();
        assert_eq!(
            prepared.update_nodes(&scene, &inserted, delta.as_ref(), Mat4::IDENTITY),
            Some(delta.len())
        );
        prepared.update_camera(camera, 1.).unwrap();
        assert_eq!(
            prepared.candidate_group_index.len(),
            prepared.candidate_groups.len()
        );
        for (index, group) in prepared.candidate_groups.iter().enumerate() {
            assert_eq!(
                prepared
                    .candidate_group_index
                    .get(&prepared.candidates[prepared.candidate_slot(group.start)].node),
                Some(&index)
            );
        }

        let original_storage = prepared.candidates.as_ptr();
        let mut edited = inserted.fork();
        edited.node_mut(ids[90]).unwrap().transform.translation.x = 2.;
        edited.node_mut(ids[11]).unwrap().transform.translation.y = 1.;
        let delta = edited.changed_nodes(&inserted).unwrap();
        assert_eq!(
            prepared.update_nodes(&inserted, &edited, delta.as_ref(), Mat4::IDENTITY),
            Some(delta.len())
        );
        assert_eq!(
            prepared.candidates.as_ptr(),
            original_storage,
            "non-structural followup must not reconstruct the candidate Vec"
        );
        prepared.update_camera(camera, 1.).unwrap();
        let full = PreparedScene::new(&edited, camera, 1.).unwrap();
        assert_eq!(
            prepared
                .candidate_groups
                .iter()
                .map(|group| (group.start, group.end, group.bounds))
                .collect::<Vec<_>>(),
            full.candidate_groups
                .iter()
                .map(|group| (group.start, group.end, group.bounds))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            prepared
                .draws
                .iter()
                .map(|draw| (draw.node, draw.world))
                .collect::<Vec<_>>(),
            full.draws
                .iter()
                .map(|draw| (draw.node, draw.world))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn root_replacement_prepares_only_changed_nodes_and_preserves_snapshots() {
        let camera =
            Camera::perspective(Vec3::new(0., 0., 10.), Vec3::ZERO, Vec3::Y, 1., 0.1, 100.);
        let mut scene = Scene::new();
        let mesh = Arc::new(Mesh::cube());
        let ids = (0..128)
            .map(|_| {
                scene
                    .insert(None, Node::new().with_mesh(mesh.clone()))
                    .unwrap()
            })
            .collect::<Vec<_>>();
        let mut prepared = PreparedScene::new(&scene, camera, 1.).unwrap();
        let mut next = scene.fork();
        next.node_mut(ids[65]).unwrap().transform.translation.x = 1.;
        next.remove(ids[3]).unwrap();
        next.insert(None, Node::new().with_mesh(mesh)).unwrap();
        let changed = next.changed_nodes(&scene).unwrap();
        assert_eq!(
            prepared.update_nodes(&scene, &next, changed.as_ref(), Mat4::IDENTITY),
            Some(3)
        );
        prepared.update_camera(camera, 1.).unwrap();
        let complete = PreparedScene::new(&next, camera, 1.).unwrap();
        assert_eq!(prepared.draws.len(), complete.draws.len());
        assert_eq!(
            prepared
                .candidate_groups
                .iter()
                .map(|group| (group.start, group.end, group.bounds))
                .collect::<Vec<_>>(),
            complete
                .candidate_groups
                .iter()
                .map(|group| (group.start, group.end, group.bounds))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            prepared
                .draws
                .iter()
                .map(|draw| draw.node)
                .collect::<Vec<_>>(),
            complete
                .draws
                .iter()
                .map(|draw| draw.node)
                .collect::<Vec<_>>()
        );
        for draw in &prepared.draws {
            let expected = complete
                .draws
                .iter()
                .find(|other| other.node == draw.node)
                .unwrap();
            assert_eq!(draw.world, expected.world);
            assert_eq!(draw.bounds, expected.bounds);
        }
        assert_eq!(scene.node(ids[65]).unwrap().transform.translation.x, 0.);
        assert!(scene.node(ids[3]).is_some());
        let mut expected = changed.into_owned();
        expected.sort_unstable();
        expected.dedup();
        assert_eq!(
            next.fork().changed_nodes(&scene).unwrap().as_ref(),
            expected
        );
    }

    #[test]
    fn blended_section_splice_publishes_draw_space_structural_delta() {
        let camera =
            Camera::perspective(Vec3::new(0., 0., 30.), Vec3::ZERO, Vec3::Y, 1., 0.1, 100.);
        let moved_camera =
            Camera::perspective(Vec3::new(2., 1., 28.), Vec3::ZERO, Vec3::Y, 1., 0.1, 100.);
        let mut scene = Scene::new();
        let opaque = Arc::new(crate::Material::new());
        let mut transparent = crate::Material::new();
        transparent.alpha_mode = AlphaMode::Blend;
        let transparent = Arc::new(transparent);
        let mesh = Arc::new(Mesh::cube());
        let ids = (0..48)
            .map(|index| {
                let material = if index % 4 == 3 {
                    transparent.clone()
                } else {
                    opaque.clone()
                };
                scene
                    .insert(
                        None,
                        Node::new()
                            .with_mesh(mesh.clone())
                            .with_materials([material])
                            .with_transform(Transform {
                                translation: Vec3::new((index % 7) as f32, 0., -(index as f32)),
                                ..Transform::IDENTITY
                            }),
                    )
                    .unwrap()
            })
            .collect::<Vec<_>>();
        let mut prepared = PreparedScene::new(&scene, camera, 1.).unwrap();
        assert!(prepared.set_gpu_culling(true));
        prepared.update_camera(camera, 1.).unwrap();
        assert!(prepared.resident_prefix_order);
        assert!(
            !prepared.opaque_resident_order,
            "a blended tail must not disable structural deltas"
        );
        let previous_draws = prepared.draws.clone();
        assert!(previous_draws.len() > prepared.candidates.len() / 2);
        let mut empty = scene.fork();
        let marker = empty.insert(None, Node::new()).unwrap();
        assert_eq!(prepared.update_nodes(&scene, &empty, &[marker], Mat4::IDENTITY), Some(1));
        prepared.update_camera(moved_camera, 1.).unwrap();
        assert_eq!(prepared.resident_delta_draws(), Some([].as_slice()));
        assert_eq!(prepared.draws.len(), previous_draws.len());

        let mut next = scene.fork();
        // A new ocean Section (blended) plus a moved land Section and one
        // removed Section: insertion, replacement and removal in one splice.
        next.insert(
            None,
            Node::new()
                .with_mesh(mesh.clone())
                .with_materials([transparent.clone()]),
        )
        .unwrap();
        next.node_mut(ids[5]).unwrap().transform.translation.x = 5.;
        next.remove(ids[9]).unwrap();
        let changed = next.changed_nodes(&scene).unwrap();
        assert_eq!(
            prepared.update_nodes(&scene, &next, changed.as_ref(), Mat4::IDENTITY),
            Some(changed.len())
        );
        let delta = prepared
            .structural_draw_delta()
            .expect("a blended splice must still publish the structural delta");
        assert_eq!(delta.previous_count, previous_draws.len());
        let mut old_cursor = 0usize;
        let mut new_cursor = 0usize;
        for edit in &delta.edits {
            assert!(edit.old.start >= old_cursor && edit.new.start >= new_cursor);
            assert_eq!(
                edit.old.start - old_cursor,
                edit.new.start - new_cursor,
                "unchanged opaque gaps must match on both sides"
            );
            old_cursor = edit.old.end;
            new_cursor = edit.new.end;
        }
        assert!(
            delta.edits.last().is_some_and(|edit| {
                edit.old.is_empty() && edit.new.len() == 1 && edit.old.end < delta.previous_count
            }),
            "the new transparent root must leave the existing tail resident"
        );

        // Geometry stays in its stable partition order as the camera moves.
        prepared.update_camera(moved_camera, 1.).unwrap();
        assert!(prepared.structural_draw_delta().is_some());

        let mut full = PreparedScene::new(&next, moved_camera, 1.).unwrap();
        full.set_gpu_culling(true);
        full.update_camera(moved_camera, 1.).unwrap();
        assert_eq!(prepared.draws.len(), full.draws.len());
        let spliced = prepared
            .draws
            .iter()
            .map(|draw| (draw.node, draw.world))
            .collect::<Vec<_>>();
        let walked = full
            .draws
            .iter()
            .map(|draw| (draw.node, draw.world))
            .collect::<Vec<_>>();
        assert_eq!(spliced, walked, "splice must reproduce the full walk order");

        // Replacing a root without changing its part count must publish
        // edits as well, including draws transitioning into the blend tail.
        let mut replaced = next.fork();
        replaced.node_mut(ids[5]).unwrap().materials = vec![transparent];
        assert_eq!(
            prepared.update_nodes(&next, &replaced, &[ids[5]], Mat4::IDENTITY),
            Some(1)
        );
        let delta = prepared.structural_draw_delta().unwrap();
        assert_eq!(delta.previous_count, full.draws.len());
        assert_eq!(delta.edits[0].old.len(), 1);
        assert!(delta.edits[0].new.is_empty());
        prepared.update_camera(camera, 1.).unwrap();
        full.update(&replaced, camera, 1.).unwrap();
        assert_eq!(prepared.blend_order, full.blend_order);
        assert!(prepared.draws.iter().zip(&full.draws).all(|(partial, full)| {
            partial.node == full.node && partial.material.id() == full.material.id()
        }));
        assert_eq!(prepared.draws.len(), full.draws.len());
    }
}
