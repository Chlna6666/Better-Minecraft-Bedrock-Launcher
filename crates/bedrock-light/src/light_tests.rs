use super::*;

#[test]
fn sky_frontier_matches_exhaustive_relaxation() {
    let mut seed = 73u32;
    for size in [[1, 29, 1], [7, 1, 6], [1, 5, 11], [7, 23, 6], [48, 11, 3]] {
        let [w, h, d] = size;
        for _ in 0..12 {
            let cells: Vec<_> = (0..w * h * d)
                .map(|_| {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    match seed >> 28 {
                        0..=1 => LightCell::OPAQUE,
                        2..=4 => LightCell::new((seed >> 8) as u8 & 15, seed as u8 & 15).unwrap(),
                        _ => LightCell::AIR,
                    }
                })
                .collect();
            let mut expected = cells.iter().map(|cell| cell.emission()).collect::<Vec<_>>();
            loop {
                let mut changed = false;
                for z in 0..d {
                    for y in (0..h).rev() {
                        for x in 0..w {
                            let p = [x, y, z];
                            let i = index(size, p);
                            let loss = cells[i].attenuation();
                            let mut sky = if y + 1 == h { 15 - loss } else { 0 };
                            let mut block = cells[i].emission();
                            for axis in 0..3 {
                                for delta in [-1, 1] {
                                    let mut q = p;
                                    q[axis] = p[axis].wrapping_add_signed(delta);
                                    if q[axis] >= size[axis] {
                                        continue;
                                    }
                                    let other = expected[index(size, q)];
                                    let direct = axis == 1 && delta == 1 && other >> 4 == 15;
                                    sky = sky.max((other >> 4).saturating_sub(if direct {
                                        loss
                                    } else {
                                        loss.max(1)
                                    }));
                                    block = block.max((other & 15).saturating_sub(loss.max(1)));
                                }
                            }
                            let value = sky << 4 | block;
                            changed |= expected[i] != value;
                            expected[i] = value;
                        }
                    }
                }
                if !changed {
                    break;
                }
            }
            assert_eq!(
                LightVolume::solve(size, &cells, true).unwrap().levels(),
                expected
            );
        }
    }
}

#[test]
fn opaque_sources_emit_but_removed_sources_do_not_leave_light() {
    let mut cells = vec![LightCell::AIR; 33];
    cells[16] = LightCell::new(15, 15).unwrap();
    let lit = LightVolume::solve([33, 1, 1], &cells, false).unwrap();
    assert_eq!(lit.packed_at([16, 0, 0]), Some(15));
    assert_eq!(lit.packed_at([30, 0, 0]), Some(1));
    assert_eq!(lit.packed_at([31, 0, 0]), Some(0));
    cells[16] = LightCell::AIR;
    assert!(
        LightVolume::solve([33, 1, 1], &cells, false)
            .unwrap()
            .levels()
            .iter()
            .all(|&n| n == 0)
    );
}

#[test]
fn roof_blocks_sky_and_openings_admit_lateral_light() {
    let size = [5, 5, 5];
    let mut cells = vec![LightCell::AIR; 125];
    for z in 0..5 {
        for x in 0..5 {
            cells[index(size, [x, 3, z])] = LightCell::OPAQUE;
        }
    }
    let closed = LightVolume::solve(size, &cells, true).unwrap();
    assert_eq!(closed.packed_at([2, 2, 2]), Some(0));
    cells[index(size, [2, 3, 2])] = LightCell::AIR;
    let open = LightVolume::solve(size, &cells, true).unwrap();
    assert_eq!(open.packed_at([2, 0, 2]), Some(15 << 4));
    assert_eq!(open.packed_at([3, 2, 2]), Some(14 << 4));
    cells[index(size, [2, 3, 2])] = LightCell::new(0, 2).unwrap();
    assert_eq!(
        LightVolume::solve(size, &cells, true)
            .unwrap()
            .packed_at([2, 3, 2]),
        Some(13 << 4)
    );
}

#[test]
fn invalid_volume_and_levels_are_rejected() {
    assert!(LightVolume::solve([0, 1, 1], &[], true).is_err());
    assert!(LightVolume::solve([u32::MAX; 3], &[], true).is_err());
    assert!(LightCell::new(16, 0).is_none());
    assert!(LightCell::new(0, 16).is_none());
}
