//! Grow only the selected fence-safe slot; replace bindings transactionally.
use super::*;

pub(super) mod bindings;
#[cfg(test)]
mod tests;

// The shader ABI uses 32-bit byte addresses. Round down to a whole
// triangle at the binding boundary, never to a partial path record.
pub(super) fn next_capacity(
    current: usize,
    required: usize,
    stride: usize,
    group: usize,
    binding_bytes: u64,
) -> Result<usize> {
    let max_bytes = binding_bytes.min(u64::from(u32::MAX)) as usize;
    let limit = max_bytes / (stride * group) * group;
    anyhow::ensure!(
        required <= limit,
        "nova stream exceeds device binding range: required={required} stride={stride} max={limit}"
    );
    if required <= current {
        return Ok(current);
    }
    Ok(required.next_power_of_two().next_multiple_of(group).min(limit))
}

pub(super) fn validate_growth_slot(
    slot: usize,
    mut occupied: impl Iterator<Item = usize>,
) -> Result<()> {
    anyhow::ensure!(
        occupied.all(|pending| pending != slot),
        "cannot grow nova frame slot {slot} while a submission still references it"
    );
    Ok(())
}

// Fourfold hysteresis keeps small allocations warm and avoids repeated
// shrink/grow at the adaptive latency boundary.
fn dormant_animation_capacity(current: usize) -> Option<usize> {
    (current >= INITIAL_ANIMATION_VALUES.saturating_mul(4)).then_some(INITIAL_ANIMATION_VALUES)
}

pub(super) fn release_buffers<D: ResourceDevice>(
    device: &mut D,
    buffers: impl IntoIterator<Item = BufferId>,
) {
    for buffer in buffers {
        if let Err(error) = device.destroy_buffer(buffer) {
            log::error!("failed to retire nova grown buffer: {error}");
        }
    }
}

impl NovaRenderer {
    /// When stable native feedback has reduced admission to one frame, slot
    /// zero suffices. Static buffers already coalesce with the active slot;
    /// release oversized private animation storage of the dormant second slot.
    /// Keep slot indices/descriptors stable and grow on demand if pressure rises.
    pub(super) fn trim_dormant_frame_capacity(&mut self) -> Result<()> {
        if self.adaptive_pacing.limit() != 1
            || self.current_frame_resource_index != 0
            || self.frame_resources.len() < 2
            || self.pending_submissions.iter().any(|pending| pending.frame_resource_index == 1)
        {
            return Ok(());
        }
        let current = self.frame_resources[1].buffers;
        let Some(target) = dormant_animation_capacity(current.animation_value_capacity) else {
            return Ok(());
        };
        self.activate_frame_resources(1)?;
        let result = self.apply_version_actions(&[], Some(target));
        // Restore the active slot even on allocation/rebind failure.
        self.activate_frame_resources(0)?;
        result
    }
}

#[cfg(test)]
mod dormant_capacity_tests {
    use super::*;
    #[test]
    fn only_large_dormant_capacity_is_reclaimed() {
        assert_eq!(dormant_animation_capacity(INITIAL_ANIMATION_VALUES), None);
        assert_eq!(dormant_animation_capacity(INITIAL_ANIMATION_VALUES * 2), None);
        assert_eq!(dormant_animation_capacity(INITIAL_ANIMATION_VALUES * 4), Some(INITIAL_ANIMATION_VALUES));
    }
}
