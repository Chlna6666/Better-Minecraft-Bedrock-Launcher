//! Scroll dependencies use state versions, not per-getter executable probes.
//! StateVersion follows longbridge/gpui-fast fast/dependencies.rs (Apache-2.0;
//! Copyright 2022-2025 Zed Industries, Inc.; Copyright 2026 Longbridge).
use crate::{EntityId, Pixels, Point, Window, StateRead, StateReadStatus, StateReadValidation, StateMutationCursor, state_generation};
use collections::FxHashMap;
use smallvec::SmallVec;
pub(crate) use crate::StateVersion;
use std::{
    cell::{Ref, RefCell, RefMut},
    num::NonZeroUsize,
    ops::{Deref, DerefMut},
};

/// Shared offset storage records actual changes at every mutable borrow,
/// including wheel, clamping, and uniform-list writes.
#[derive(Debug)]
pub(crate) struct ScrollOffset {
    value: RefCell<Point<Pixels>>,
    pub(crate) version: StateVersion,
}

impl Default for ScrollOffset {
    fn default() -> Self {
        Self {
            value: RefCell::default(),
            version: StateVersion::placement(),
        }
    }
}

impl ScrollOffset {
    pub(crate) fn borrow(&self) -> Ref<'_, Point<Pixels>> {
        self.value.borrow()
    }

    pub(crate) fn borrow_mut(&self) -> OffsetWrite<'_> {
        let value = self.value.borrow_mut();
        let before = *value;
        OffsetWrite { value, before, version: &self.version }
    }
}

pub(crate) struct OffsetWrite<'a> {
    value: RefMut<'a, Point<Pixels>>,
    before: Point<Pixels>,
    version: &'a StateVersion,
}

impl Deref for OffsetWrite<'_> {
    type Target = Point<Pixels>;
    fn deref(&self) -> &Self::Target { &self.value }
}

impl DerefMut for OffsetWrite<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target { &mut self.value }
}

impl Drop for OffsetWrite<'_> {
    fn drop(&mut self) {
        self.version.bump_if(*self.value != self.before);
    }
}

/// The existing native capture key, not a second capture owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MountedScrollBinding {
    Row(u64),
    View(u64),
}

use super::frame::{MouseIdentity, MouseListenerStore, ReplayMouseIdentity, RecordId, RecordPages, RecordOwnerSplice};
use super::{RecordSplicePlan, SpliceSource};
use std::ops::{Index, IndexMut, Range};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MountedListener {
    Native(MouseIdentity),
    #[cfg(test)]
    Fixture(usize),
}

#[derive(Clone)]
pub(crate) struct MountedScrollSource {
    listener: MountedListener,
    owner: EntityId,
    read: StateRead,
    binding: Option<MountedScrollBinding>,
}

impl MountedScrollSource {
    pub(super) fn new_native(listener: MouseIdentity, owner: EntityId, version: &StateVersion) -> Self {
        Self { listener: MountedListener::Native(listener), owner,
            read: StateRead::new(version), binding: None }
    }

    #[cfg(test)]
    fn new(listener_index: usize, owner: EntityId, version: &StateVersion) -> Self {
        Self { listener: MountedListener::Fixture(listener_index), owner,
            read: StateRead::new(version), binding: None }
    }

    pub(super) fn listener_position(&self, mouse: &MouseListenerStore) -> Option<usize> {
        match self.listener {
            MountedListener::Native(identity) => mouse.resolve_identity(identity),
            #[cfg(test)]
            MountedListener::Fixture(index) => (index < mouse.len()).then_some(index),
        }
    }

    pub(super) fn owner(&self) -> EntityId {
        self.owner
    }

    pub(super) fn binding(&self) -> Option<MountedScrollBinding> {
        self.binding
    }

    pub(super) fn changed_for(&self, owner: EntityId, version: &StateVersion) -> bool {
        self.owner == owner && self.read.belongs_to(version)
            && self.read.status() == StateReadStatus::Changed
    }

    pub(super) fn unchanged(&self) -> bool {
        self.read.status() == StateReadStatus::Unchanged
    }

    /// A retained physical slot carries the same route membership.
    /// Keep identical read snapshots and update only candidate metadata.
    fn refresh_from(&mut self, candidate: &mut Self) {
        debug_assert_eq!(self.read.id(), candidate.read.id());
        if self.listener != candidate.listener { self.listener = candidate.listener; }
        if self.owner != candidate.owner { self.owner = candidate.owner; }
        if self.binding != candidate.binding { self.binding = candidate.binding; }
        if self.read != candidate.read { std::mem::swap(&mut self.read, &mut candidate.read); }
    }

    pub(super) fn publish_read(&mut self, read: StateRead) {
        debug_assert_eq!(self.read.id(), read.id());
        self.read = read;
    }

    #[cfg(test)]
    fn matches_relocated(&self, previous: &Self, mouse: &super::RecordSplicePlan) -> bool {
        let (MountedListener::Fixture(next), MountedListener::Fixture(old)) =
            (self.listener, previous.listener) else { return false; };
        self.owner == previous.owner && self.read.id() == previous.read.id()
            && self.binding == previous.binding
            && old.checked_add(1).and_then(|end| mouse.retained_range(old..end))
                .is_some_and(|range| range.start == next)
    }

    pub(super) fn acknowledge(&mut self, version: &StateVersion) {
        debug_assert!(self.read.belongs_to(version));
        self.read = StateRead::new(version);
    }
}

/// The build frame remains a compact append-only stream. Only qualified
/// large structural edits promote the committed owner to native pages.
pub(super) enum MountedSourceStorage {
    Compact(Vec<MountedScrollSource>),
    Paged(Box<RecordPages<MountedScrollSource>>),
}

impl Default for MountedSourceStorage {
    fn default() -> Self { Self::Compact(Vec::new()) }
}

#[derive(Clone, Copy)]
pub(super) enum MountedSourceView<'a> {
    Compact(&'a [MountedScrollSource]),
    Paged(&'a RecordPages<MountedScrollSource>),
}

impl<'a> MountedSourceView<'a> {
    fn len(self) -> usize {
        match self { Self::Compact(s) => s.len(), Self::Paged(s) => s.len() }
    }
    fn is_empty(self) -> bool { self.len() == 0 }
    fn paged(self) -> bool { matches!(self, Self::Paged(_)) }
    fn get(self, ordinal: usize) -> Option<&'a MountedScrollSource> {
        match self { Self::Compact(s) => s.get(ordinal), Self::Paged(s) => s.get(ordinal) }
    }
    fn iter(self) -> impl DoubleEndedIterator<Item = &'a MountedScrollSource> + 'a {
        let (compact, paged) = match self {
            Self::Compact(s) => (Some(s), None),
            Self::Paged(s) => (None, Some(s)),
        };
        compact.into_iter().flat_map(|s| s.iter()).chain(paged.into_iter().flat_map(|s| s.iter()))
    }
    fn range(self, range: Range<usize>) -> impl Iterator<Item = &'a MountedScrollSource> + 'a {
        let (compact, paged) = match self {
            Self::Compact(s) => (Some(&s[range.clone()]), None),
            Self::Paged(s) => (None, Some(s)),
        };
        compact.into_iter().flat_map(|s| s.iter()).chain(paged.into_iter().flat_map(move |s| s.range(range.clone())))
    }
    fn route_key(self, ordinal: usize) -> Option<usize> {
        match self {
            Self::Compact(s) => (ordinal < s.len()).then_some(ordinal),
            Self::Paged(s) => native_route_word(s.identity(ordinal)?),
        }
    }
    fn resolve_route(self, key: usize) -> Option<(usize, &'a MountedScrollSource)> {
        match self {
            Self::Compact(s) => Some((key, s.get(key)?)),
            Self::Paged(s) => s.resolve(RecordId::from_bits(u64::try_from(key).ok()?)?),
        }
    }
}

fn native_route_word(id: RecordId) -> Option<usize> {
    let word = usize::try_from(id.bits()).ok()?;
    (word < SHARED_ROUTE).then_some(word)
}

// Apply verified deltas to the old physical records before a prepared
// owner transfer. Cuts then carry the updated binding with their payload;
// no post-adoption rank projection or stable metadata refresh is needed.
fn publish_paged_bindings(sources: &mut RecordPages<MountedScrollSource>,
    changes: &[(usize, Option<MountedScrollBinding>)],
) {
    for &(key, binding) in changes {
        let identity = RecordId::from_bits(key as u64).expect("authenticated binding identity");
        sources.get_mut_by_identity(identity).expect("live retained binding").binding = binding;
    }
}

impl MountedSourceStorage {
    pub(super) fn view(&self) -> MountedSourceView<'_> {
        match self { Self::Compact(s) => MountedSourceView::Compact(s), Self::Paged(s) => MountedSourceView::Paged(s) }
    }
    pub(super) fn len(&self) -> usize { self.view().len() }
    pub(super) fn is_empty(&self) -> bool { self.len() == 0 }
    pub(super) fn get(&self, index: usize) -> Option<&MountedScrollSource> { self.view().get(index) }
    #[cfg(test)]
    pub(super) fn iter(&self) -> impl DoubleEndedIterator<Item = &MountedScrollSource> { self.view().iter() }
    pub(super) fn compact_mut(&mut self) -> &mut Vec<MountedScrollSource> {
        match self {
            Self::Compact(s) => s,
            Self::Paged(_) => panic!("build source storage must be compact"),
        }
    }
    pub(super) fn push(&mut self, source: MountedScrollSource) { self.compact_mut().push(source); }
    pub(super) fn clear(&mut self) {
        match self {
            Self::Compact(s) => s.clear(),
            Self::Paged(_) => *self = Self::default(),
        }
    }
    pub(super) fn capacity(&self) -> usize {
        match self { Self::Compact(s) => s.capacity(), Self::Paged(s) => s.capacity() }
    }
    pub(super) fn retained_inline_bytes(&self) -> usize {
        match self {
            Self::Compact(s) => s.capacity().saturating_mul(std::mem::size_of::<MountedScrollSource>()),
            Self::Paged(s) => std::mem::size_of::<RecordPages<MountedScrollSource>>()
                .saturating_add(s.retained_inline_bytes()),
        }
    }
    pub(super) fn shrink_to(&mut self, floor: usize) {
        match self { Self::Compact(s) => s.shrink_to(floor), Self::Paged(s) => s.shrink_to(floor) }
    }
    fn promote(&mut self) -> &mut RecordPages<MountedScrollSource> {
        if let Self::Compact(s) = self {
            *self = Self::Paged(Box::new(std::mem::take(s).into_iter().collect()));
        }
        match self { Self::Paged(s) => s, Self::Compact(_) => unreachable!() }
    }
}

impl Index<usize> for MountedSourceStorage {
    type Output = MountedScrollSource;
    fn index(&self, ordinal: usize) -> &Self::Output { self.get(ordinal).expect("mounted source rank") }
}
impl IndexMut<usize> for MountedSourceStorage {
    fn index_mut(&mut self, ordinal: usize) -> &mut Self::Output {
        match self { Self::Compact(s) => &mut s[ordinal], Self::Paged(s) => &mut s[ordinal] }
    }
}

// State identity owns the route directory. A single source uses one
// machine word; only repeated states allocate a shared occurrence list.
// Compact keys are ordinals; paged keys encode the native RecordId.
// The high bit tags shared groups. Native promotion requires every
// published identity to fit below that bit.
const SHARED_ROUTE: usize = 1 << (usize::BITS - 1);

// Inline and hashed storage are mutually exclusive. A small frame
// pays for neither a heap table nor a redundant SmallVec descriptor.
#[cfg_attr(test, derive(Clone, Debug, PartialEq, Eq))]
enum StateRouteSlots {
    Inline { entries: [(usize, usize); 4], len: usize },
    Indexed(FxHashMap<usize, usize>),
}

impl Default for StateRouteSlots {
    fn default() -> Self {
        Self::Inline { entries: [(0, 0); 4], len: 0 }
    }
}

#[derive(Default)]
#[cfg_attr(test, derive(Clone, Debug, PartialEq, Eq))]
pub(super) struct MountedStateRoutes {
    slots: StateRouteSlots,
    shared: Vec<SharedStateRoute>,
    len: usize,
}

#[cfg_attr(test, derive(Clone, Debug, PartialEq, Eq))]
struct SharedStateRoute {
    id: usize,
    indices: SmallVec<[usize; 2]>,
}

impl MountedStateRoutes {
    fn slot(&self, id: usize) -> Option<&usize> {
        match &self.slots {
            StateRouteSlots::Inline { entries, len } =>
                entries[..*len].iter().find_map(|(key, slot)| (*key == id).then_some(slot)),
            StateRouteSlots::Indexed(indexed) => indexed.get(&id),
        }
    }

    fn occurrences<'a>(&'a self, slot: &'a usize) -> &'a [usize] {
        if *slot & SHARED_ROUTE == 0 { std::slice::from_ref(slot) }
        else { &self.shared[*slot & !SHARED_ROUTE].indices }
    }

    fn get(&self, id: usize) -> &[usize] {
        self.slot(id).map_or(&[], |slot| self.occurrences(slot))
    }

    fn insert_shared(id: usize, slot: &mut usize, shared: &mut Vec<SharedStateRoute>, index: usize) {
        if *slot & SHARED_ROUTE == 0 {
            let group = shared.len();
            debug_assert!(group < SHARED_ROUTE);
            debug_assert_ne!(*slot, index);
            shared.push(SharedStateRoute { id, indices: smallvec::smallvec![(*slot).min(index), (*slot).max(index)] });
            *slot = SHARED_ROUTE | group;
        } else {
            let indices = &mut shared[*slot & !SHARED_ROUTE].indices;
            if indices.last().is_some_and(|&last| last < index) {
                indices.push(index);
            } else {
                let at = indices.binary_search(&index).expect_err("unique source ordinal");
                indices.insert(at, index);
            }
        }
    }

    fn append(&mut self, id: usize, index: usize) {
        debug_assert_eq!(index, self.len);
        self.insert(id, index);
    }

    fn insert(&mut self, id: usize, index: usize) {
        debug_assert!(index < SHARED_ROUTE);
        self.len += 1;
        if let StateRouteSlots::Inline { entries, len } = &mut self.slots {
            if let Some((_, slot)) = entries[..*len].iter_mut().find(|(key, _)| *key == id) {
                Self::insert_shared(id, slot, &mut self.shared, index);
                return;
            }
            if *len < entries.len() {
                entries[*len] = (id, index);
                *len += 1;
                return;
            }
            let mut indexed = FxHashMap::default();
            indexed.reserve(*len + 1);
            indexed.extend(entries[..*len].iter().copied());
            self.slots = StateRouteSlots::Indexed(indexed);
        }
        let StateRouteSlots::Indexed(indexed) = &mut self.slots else { unreachable!() };
        let slot = indexed.entry(id).or_insert(index);
        if *slot != index {
            Self::insert_shared(id, slot, &mut self.shared, index);
        }
    }

    fn replace_slot(&mut self, id: usize, value: Option<usize>) {
        match &mut self.slots {
            StateRouteSlots::Inline { entries, len } => {
                let at = entries[..*len].iter().position(|(key, _)| *key == id)
                    .expect("live route key");
                if let Some(value) = value { entries[at].1 = value; }
                else {
                    *len -= 1;
                    entries[at] = entries[*len];
                    entries[*len] = (0, 0);
                }
            }
            StateRouteSlots::Indexed(indexed) => {
                if let Some(value) = value {
                    *indexed.get_mut(&id).expect("live route key") = value;
                } else { indexed.remove(&id).expect("live route key"); }
            }
        }
    }

    /// Retire a single authenticated occurrence. Collapse singleton
    /// groups and repair the compact directory when a group moves.
    fn remove(&mut self, id: usize, index: usize) {
        let slot = *self.slot(id).expect("live route key");
        if slot & SHARED_ROUTE == 0 {
            assert_eq!(slot, index, "live singleton occurrence");
            self.replace_slot(id, None);
        } else {
            let group = slot & !SHARED_ROUTE;
            let indices = &mut self.shared[group].indices;
            let at = indices.binary_search(&index).expect("live shared occurrence");
            indices.remove(at);
            if indices.len() == 1 {
                let remaining = indices[0];
                self.replace_slot(id, Some(remaining));
                self.shared.swap_remove(group);
                if let Some(moved_id) = self.shared.get(group).map(|moved| moved.id) {
                    self.replace_slot(moved_id, Some(SHARED_ROUTE | group));
                }
            } else {
                // A large shared group may have shrunk substantially.
                // Keep tiny groups inline rather than pinning old capacity.
                if indices.len() <= 2 && indices.spilled() { indices.shrink_to_fit(); }
                else if indices.capacity() > indices.len().saturating_mul(4) {
                    indices.shrink_to_fit();
                }
            }
        }
        self.len -= 1;
    }

    fn iter(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        let (inline, indexed) = match &self.slots {
            StateRouteSlots::Inline { entries, len } => (Some(entries[..*len].iter()), None),
            StateRouteSlots::Indexed(indexed) => (None, Some(indexed.iter())),
        };
        inline.into_iter().flatten().map(|(id, slot)| (*id, slot))
            .chain(indexed.into_iter().flatten().map(|(id, slot)| (*id, slot)))
            .flat_map(move |(id, slot)| self.occurrences(slot).iter().map(move |&index| (id, index)))
    }

    fn is_empty(&self) -> bool { self.len == 0 }

    fn clear(&mut self) {
        match &mut self.slots {
            StateRouteSlots::Inline { entries, len } => {
                *entries = [(0, 0); 4];
                *len = 0;
            }
            StateRouteSlots::Indexed(indexed) => indexed.clear(),
        }
        self.shared.clear();
        self.len = 0;
    }

    fn trim(&mut self, target: usize) {
        if let StateRouteSlots::Indexed(indexed) = &mut self.slots
            && indexed.capacity() > target.saturating_mul(4)
        {
            indexed.shrink_to(target);
        }
        if self.shared.capacity() > target.saturating_mul(4) {
            self.shared.shrink_to_fit();
        }
    }

    #[cfg(test)]
    fn hash_capacity(&self) -> usize {
        match &self.slots {
            StateRouteSlots::Inline { .. } => 0,
            StateRouteSlots::Indexed(indexed) => indexed.capacity(),
        }
    }
}

// Capture-only owner matching. A unique state needs no additional owner
// slot after its listener arrives; use the source itself. Owner slots
// survive only for pending captures and repeated-state ambiguity.
type RegistrationKey = (EntityId, usize);

enum RegistrationSlot {
    Vacant,
    Source(usize),
    Pending(StateRead, MountedScrollBinding),
    Bound(usize),
    Ambiguous,
}

const ROUTE_DELTA_LIMIT: usize = 8;

// The borrowed directory and its observation cursor belong to the same
// committed frame. The cursor is not a proof of candidate read versions.
pub(super) type PreviousMountedRoutes<'a> = (
    &'a MountedStateRoutes,
    MountedSourceView<'a>,
    Option<StateMutationCursor>,
);

#[derive(Clone, Copy)]
struct RouteChange {
    ordinal: usize,
    old: Option<NonZeroUsize>,
    new: usize,
}

impl RouteChange {
    fn old_id(self) -> Option<usize> { self.old.map(NonZeroUsize::get) }
}

#[derive(Clone, Copy)]
enum ObservedRoute {
    Empty,
    Single(usize),
    Shared,
}

impl ObservedRoute {
    fn from_slice(routes: &[usize]) -> Self {
        match routes {
            [] => Self::Empty,
            [index] => Self::Single(*index),
            _ => Self::Shared,
        }
    }
}

// Stable claims do not need to copy a binding or resolve the source a
// second time at publication. One word covers 64 consecutive source
// ranks, including sparse claims inside that word. Repeated words are
// legal in scratch (out-of-order claims); overlapping bits are not.
#[derive(Clone, Copy)]
struct StableClaimWord {
    base: usize,
    mask: u64,
}

impl StableClaimWord {
    const WIDTH: usize = u64::BITS as usize;

    fn for_rank(rank: usize) -> Self {
        Self { base: rank / Self::WIDTH * Self::WIDTH,
            mask: 1u64 << (rank % Self::WIDTH) }
    }

    fn low_mask(bits: usize) -> u64 {
        if bits == 0 { 0 } else { u64::MAX >> (Self::WIDTH - bits) }
    }

    fn range_mask(base: usize, range: &Range<usize>) -> u64 {
        let start = range.start.saturating_sub(base).min(Self::WIDTH);
        let end = range.end.saturating_sub(base).min(Self::WIDTH);
        Self::low_mask(end) & !Self::low_mask(start)
    }

    fn ranks(self) -> impl Iterator<Item = usize> {
        let mut mask = self.mask;
        std::iter::from_fn(move || {
            if mask == 0 { return None; }
            let rank = self.base + mask.trailing_zeros() as usize;
            mask &= mask - 1;
            Some(rank)
        })
    }
}

#[derive(Default)]
struct StableClaims {
    words: Vec<StableClaimWord>,
}

impl StableClaims {
    fn is_empty(&self) -> bool { self.words.is_empty() }

    fn push(&mut self, rank: usize) {
        let word = StableClaimWord::for_rank(rank);
        if let Some(last) = self.words.last_mut()
            && last.base == word.base && last.mask & word.mask == 0
        {
            last.mask |= word.mask;
        } else {
            // Preserve duplicate occurrences for ordinary fallback.
            self.words.push(word);
        }
    }

    fn certify(&mut self, end: usize, edits: &[SourceGap]) -> Option<usize> {
        if !self.words.is_sorted_by_key(|word| word.base) {
            self.words.sort_unstable_by_key(|word| word.base);
        }
        let mut previous_base = None;
        let mut seen = 0;
        let mut count = 0;
        for word in &self.words {
            if previous_base != Some(word.base) {
                previous_base = Some(word.base);
                seen = 0;
            }
            if seen & word.mask != 0
                || word.mask & !StableClaimWord::range_mask(word.base, &(0..end)) != 0
                || edits.iter().any(|(retired, _)| word.mask
                    & StableClaimWord::range_mask(word.base, retired) != 0)
            { return None; }
            seen |= word.mask;
            count += word.mask.count_ones() as usize;
        }
        // Merge only after proving no overlap, so a failed transaction
        // still has every original claim for ordinary admission.
        self.words.dedup_by(|later, earlier| {
            if later.base != earlier.base { return false; }
            earlier.mask |= later.mask;
            true
        });
        Some(count)
    }

    fn mask_at(&self, base: usize) -> u64 {
        self.words.binary_search_by_key(&base, |word| word.base)
            .ok().map_or(0, |index| self.words[index].mask)
    }

    fn contains(&self, rank: usize) -> bool {
        let word = StableClaimWord::for_rank(rank);
        self.mask_at(word.base) & word.mask != 0
    }

    // Walk only uncovered bits in retained spans. Missing binding
    // discovery is bounded by actual unclaimed record probes, not by
    // the length of a dense stable claim run.
    fn unclaimed(&self, range: Range<usize>) -> impl Iterator<Item = usize> + '_ {
        let first = range.start / StableClaimWord::WIDTH * StableClaimWord::WIDTH;
        let end = range.end;
        let start = self.words.partition_point(|word| word.base < first);
        let mut words = self.words[start..].iter().peekable();
        (first..end).step_by(StableClaimWord::WIDTH).flat_map(move |base| {
            let mask = if words.peek().is_some_and(|word| word.base == base) {
                words.next().unwrap().mask
            } else { 0 };
            StableClaimWord { base, mask: StableClaimWord::range_mask(base, &range)
                & !mask }.ranks()
        })
    }
}

#[derive(Default)]
pub(super) struct MountedScrollRegistration {
    routes: MountedStateRoutes,
    inline: SmallVec<[(RegistrationKey, RegistrationSlot); 2]>,
    indexed: FxHashMap<RegistrationKey, RegistrationSlot>,
    active: bool,
    failed: bool,
    pending: usize,
    // Ordered native replay is the retained side of the source edit
    // stream. The compact candidate Vec holds entering records only.
    // Every sealed edit pairs an old gap with an entering slice.
    replay_prefix: usize,
    replay_edits: Vec<SourceGap>,
    replay_entering: usize,
    // Fresh state claims can precede their listener. Keep only bounded
    // entering claims; retained claims need no copied read snapshot.
    entering_claims: Vec<(EntityId, StateRead, MountedScrollBinding)>,
    // Stable binding coverage is compressed; only actual binding deltas
    // carry a payload. Both are provisional until source publication.
    stable_claims: StableClaims,
    replay_claims: Vec<(usize, MountedScrollBinding)>,
    claims: usize,
    // The committed directory is borrowed, never moved out of the
    // live frame. Only the authenticated prefix participates in claims.
    borrowing: bool,
    observed: usize,
    changes: SmallVec<[RouteChange; 2]>,
    // Only different snapshots need a new status probe. Identical reads
    // inherit the committed dirty identities and bounded mutation history.
    cursor: Option<StateMutationCursor>,
    dirty_states: SmallVec<[usize; 2]>,
}

impl MountedScrollRegistration {
    fn slot(&mut self, key: RegistrationKey) -> &mut RegistrationSlot {
        if self.indexed.is_empty() {
            if let Some(index) = self.inline.iter().position(|(existing, _)| *existing == key) {
                return &mut self.inline[index].1;
            }
            if self.inline.len() < self.inline.inline_size() {
                self.inline.push((key, RegistrationSlot::Vacant));
                return &mut self.inline.last_mut().unwrap().1;
            }
            self.indexed.extend(self.inline.drain(..));
        }
        self.indexed.entry(key).or_insert(RegistrationSlot::Vacant)
    }

    fn take_slot(&mut self, key: RegistrationKey) -> RegistrationSlot {
        if self.indexed.is_empty() {
            self.inline.iter().position(|(existing, _)| *existing == key)
                .map_or(RegistrationSlot::Vacant, |index| self.inline.swap_remove(index).1)
        } else {
            self.indexed.remove(&key).unwrap_or(RegistrationSlot::Vacant)
        }
    }

    pub(super) fn invalidate(&mut self) { self.failed = true; }

    pub(super) fn has_deferred_sources(&self) -> bool {
        self.replay_prefix != 0 || self.replay_entering != 0
            || !self.stable_claims.is_empty() || !self.replay_claims.is_empty()
            || !self.entering_claims.is_empty()
    }

    fn defer_capture_claim(
        &mut self, old: MountedSourceView<'_>, routes: &MountedStateRoutes,
        owner: EntityId, read: Option<&StateRead>, binding: MountedScrollBinding,
    ) -> bool {
        if self.active || self.failed { return false; }
        let Some(read) = read else { return false; };
        let keys = routes.get(read.id());
        if keys.is_empty() || keys.len() > ROUTE_DELTA_LIMIT { return false; }
        let mut matched = None;
        for &key in keys {
            let Some((rank, source)) = old.resolve_route(key) else { return false; };
            if source.owner != owner { continue; }
            // Shared states can be admitted only when the capture owner
            // has a unique occurrence with the exact snapshot.
            if matched.is_some() || &source.read != read { return false; }
            matched = Some((rank, source.binding));
        }
        let Some((rank, old_binding)) = matched else { return false; };
        if old_binding == Some(binding) {
            self.stable_claims.push(rank);
        } else {
            self.replay_claims.push((rank, binding));
        }
        true
    }

    fn sealed_entering(&self) -> usize {
        self.replay_edits.last().map_or(0, |(_, entering)| entering.end)
    }

    fn retired_count(&self) -> usize {
        self.replay_edits.iter().map(|(old, _)| old.len()).sum()
    }

    fn can_defer_entering(&self, old: MountedSourceView<'_>, entering_len: usize) -> bool {
        !self.active && !self.failed && entering_len == self.replay_entering
            && (old.paged() || (self.replay_prefix == old.len()
                && self.replay_prefix != 0 && self.replay_edits.is_empty()))
            && self.retired_count() + entering_len <= SOURCE_EDIT_BUDGET
    }

    fn defer_entering_claim(
        &mut self, old: MountedSourceView<'_>, routes: &MountedStateRoutes,
        entering_len: usize, owner: EntityId, read: Option<&StateRead>,
        binding: MountedScrollBinding,
    ) -> bool {
        let Some(read) = read else { return false; };
        if !self.can_defer_entering(old, entering_len)
            || routes.slot(read.id()).is_some()
            || self.entering_claims.len() >= SOURCE_EDIT_BUDGET
        { return false; }
        self.entering_claims.push((owner, read.clone(), binding));
        true
    }

    fn defer_replay_range(
        &mut self, range: &Range<usize>, entering_len: usize, allow_edits: bool,
    ) -> bool {
        if self.active || self.failed || entering_len != self.replay_entering
            || range.start < self.replay_prefix || range.is_empty()
        { return false; }
        let entering_start = self.sealed_entering();
        let retired = range.start - self.replay_prefix;
        if retired != 0 || entering_start != entering_len {
            if !allow_edits || self.replay_edits.len() == SOURCE_GAP_LIMIT
                || self.retired_count() + retired + entering_len > SOURCE_EDIT_BUDGET
            { return false; }
            self.replay_edits.push((self.replay_prefix..range.start, entering_start..entering_len));
        }
        self.replay_prefix = range.end;
        true
    }

    #[cfg(test)]
    fn defer_replay_prefix(&mut self, range: &Range<usize>, compact_empty: bool, allow_gaps: bool) -> bool {
        compact_empty && self.defer_replay_range(range, 0, allow_gaps)
    }

    fn materialize_replay_prefix(&mut self, old: MountedSourceView<'_>,
        next: &mut Vec<MountedScrollSource>, previous: Option<PreviousMountedRoutes<'_>>,
    ) {
        if !self.has_deferred_sources() { return; }
        let end = std::mem::take(&mut self.replay_prefix);
        debug_assert!(!self.active && next.len() == self.replay_entering);
        self.replay_entering = 0;
        let mut entering = if next.is_empty() { Vec::new() } else { std::mem::take(next) }.into_iter();
        let mut start = 0;
        for (gap, replacement) in self.replay_edits.drain(..) {
            next.extend(old.range(start..gap.start).cloned());
            next.extend(entering.by_ref().take(replacement.len()));
            start = gap.end;
        }
        next.extend(old.range(start..end).cloned());
        next.extend(entering);
        // Do not inherit old binding evidence in the ordinary path.
        // Authenticate all concrete records before replaying claims.
        self.appended_with_previous(next, 0, previous);
        let stable = std::mem::take(&mut self.stable_claims);
        for rank in stable.words.into_iter().flat_map(StableClaimWord::ranks) {
            let source = old.get(rank).expect("authenticated stable claim");
            let binding = source.binding.expect("stable claim has a committed binding");
            self.claim_with_previous(next, source.owner, Some(&source.read), binding, previous);
        }
        let claims = std::mem::take(&mut self.replay_claims);
        for (rank, binding) in claims {
            let source = old.get(rank).expect("authenticated replay claim");
            self.claim_with_previous(next, source.owner, Some(&source.read), binding, previous);
        }
        let claims = std::mem::take(&mut self.entering_claims);
        for (owner, read, binding) in claims {
            self.claim_with_previous(next, owner, Some(&read), binding, previous);
        }
    }

    fn observed_routes(&self, id: usize,
        previous: Option<PreviousMountedRoutes<'_>>,
    ) -> ObservedRoute {
        if !self.borrowing {
            return ObservedRoute::from_slice(self.routes.get(id));
        }
        let (index, sources, _) = previous.expect("live committed route directory");
        let routes = index.get(id);
        let mut projected = SmallVec::<[usize; ROUTE_DELTA_LIMIT]>::new();
        let routes = if sources.paged() {
            // Large shared buckets materialize the ordinal build path
            // before entering here, bounding repeated projection work.
            for &key in routes {
                let (rank, _) = sources.resolve_route(key).expect("authenticated native route");
                if rank < self.observed { projected.push(rank); }
            }
            projected.as_slice()
        } else {
            &routes[..routes.partition_point(|&index| index < self.observed)]
        };
        if self.changes.is_empty() { return ObservedRoute::from_slice(routes); }
        // Only observed edits can affect this lookup. Count the
        // original prefix minus retired occurrences plus entering ones;
        // a unique result needs its ordinal, not an allocated list.
        let mut removed = 0;
        let mut added = 0;
        let mut first_added = None;
        for change in &self.changes {
            if change.old_id() == Some(id) { removed += 1; }
            if change.new == id {
                added += 1;
                first_added = Some(change.ordinal);
            }
        }
        if removed == 0 && added == 0 { return ObservedRoute::from_slice(routes); }
        let count = routes.len() - removed + added;
        match count {
            0 => ObservedRoute::Empty,
            1 => {
                let index = first_added
                    .or_else(|| routes.iter().copied().find(|&rank| !self.changes.iter()
                        .any(|change| change.ordinal == rank && change.old_id() == Some(id))))
                    .expect("authenticated singleton");
                ObservedRoute::Single(index)
            }
            _ => ObservedRoute::Shared,
        }
    }

    fn materialize_observed(&mut self, sources: &[MountedScrollSource]) {
        debug_assert!(self.borrowing && self.routes.is_empty());
        self.borrowing = false;
        self.changes.clear();
        self.cursor = None;
        self.dirty_states.clear();
        for (rank, source) in sources[..self.observed].iter().enumerate() {
            self.routes.append(source.read.id(), rank);
        }
    }

    fn observe(&mut self, sources: &mut [MountedScrollSource], index: usize,
        previous: Option<PreviousMountedRoutes<'_>>,
    ) {
        if index != self.observed { self.failed = true; return; }
        let key = (sources[index].owner, sources[index].read.id());
        let old_read = if self.borrowing {
            previous.and_then(|(_, old, _)| old.get(index))
                .map(|source| &source.read)
        } else {
            None
        };
        let old_id = old_read.map(StateRead::id);
        if self.borrowing && (previous.is_none()
            || previous.is_some_and(|(routes, sources, _)| sources.paged()
                && routes.get(key.1).len() > ROUTE_DELTA_LIMIT)
            || self.changes.len() >= ROUTE_DELTA_LIMIT && old_id != Some(key.1))
        {
            self.materialize_observed(sources);
        }
        if self.cursor.is_some() {
            if previous.and_then(|(_, _, cursor)| cursor) != self.cursor {
                self.cursor = None;
                self.dirty_states.clear();
            } else if old_read != Some(&sources[index].read) && !sources[index].unchanged() {
                // A carried snapshot may already be stale before the old
                // cursor, including a different version of the same state.
                // One state may own many stale snapshots. Budget the
                // distinct identities, not their current frame positions.
                if !self.dirty_states.contains(&key.1) {
                    if self.dirty_states.len() == ROUTE_DELTA_LIMIT {
                        self.cursor = None;
                        self.dirty_states.clear();
                    } else {
                        self.dirty_states.push(key.1);
                    }
                }
            }
        }
        let routes = self.observed_routes(key.1, previous);
        let first = match routes {
            ObservedRoute::Single(first) => Some(first),
            _ => None,
        };
        let repeated = !matches!(routes, ObservedRoute::Empty);
        if let Some(first) = first {
            let source = &sources[first];
            let slot = self.slot((source.owner, key.1));
            debug_assert!(matches!(slot, RegistrationSlot::Vacant));
            *slot = if source.binding.is_some() { RegistrationSlot::Bound(first) }
                else { RegistrationSlot::Source(first) };
        }
        if self.borrowing {
            if old_id != Some(key.1) {
                self.changes.push(RouteChange {
                    ordinal: index,
                    old: old_id.map(|id| NonZeroUsize::new(id).expect("nonzero state identity")),
                    new: key.1,
                });
            }
        } else { self.routes.append(key.1, index); }
        self.observed += 1;

        let previous = if repeated {
            std::mem::replace(self.slot(key), RegistrationSlot::Ambiguous)
        } else {
            self.take_slot(key)
        };
        let next = match previous {
            RegistrationSlot::Vacant => RegistrationSlot::Source(index),
            RegistrationSlot::Pending(read, binding) => {
                if sources[index].read == read {
                    sources[index].binding = Some(binding);
                    self.pending -= 1;
                    RegistrationSlot::Bound(index)
                } else {
                    self.failed = true;
                    RegistrationSlot::Ambiguous
                }
            }
            RegistrationSlot::Bound(previous) => {
                sources[previous].binding = None;
                self.failed = true;
                RegistrationSlot::Ambiguous
            }
            RegistrationSlot::Source(_) | RegistrationSlot::Ambiguous => RegistrationSlot::Ambiguous,
        };
        if repeated { *self.slot(key) = next; }
    }

    /// Sources arrive in listener order. Replay bindings must be
    /// authenticated against the current build, not copied as evidence.
    pub(super) fn appended_with_previous(&mut self, sources: &mut [MountedScrollSource], start: usize,
        previous: Option<PreviousMountedRoutes<'_>>,
    ) {
        debug_assert!(self.replay_prefix == 0 && self.replay_entering == 0,
            "materialize retained source stream before append");
        for index in start..sources.len() {
            sources[index].binding = None;
            if self.active && !self.failed { self.observe(sources, index, previous); }
        }
    }

    #[cfg(test)]
    fn appended(&mut self, sources: &mut [MountedScrollSource], start: usize) {
        self.appended_with_previous(sources, start, None);
    }

    pub(super) fn claim_with_previous(&mut self, sources: &mut [MountedScrollSource], owner: EntityId,
        read: Option<&StateRead>, binding: MountedScrollBinding,
        previous: Option<PreviousMountedRoutes<'_>>,
    ) {
        debug_assert!(self.replay_prefix == 0 && self.replay_entering == 0,
            "materialize retained source stream before claim");
        if self.failed { return; }
        let Some(read) = read else { self.failed = true; return; };
        self.claims += 1;
        // No capture: no directory construction. The first real claim
        // backfills only the listener prefix that predates admission.
        if !self.active {
            self.active = true;
            self.borrowing = previous.is_some();
            self.cursor = previous.and_then(|(_, _, cursor)| cursor);
            for index in 0..sources.len() {
                if self.failed { return; }
                self.observe(sources, index, previous);
            }
        }
        if self.failed { return; }
        if self.borrowing && (previous.is_none() || previous.is_some_and(|(routes, sources, _)|
            sources.paged() && routes.get(read.id()).len() > ROUTE_DELTA_LIMIT)) {
            self.materialize_observed(sources);
        }
        let key = (owner, read.id());
        if let ObservedRoute::Single(index) = self.observed_routes(key.1, previous)
            && sources[index].owner == owner
        {
            let source = &mut sources[index];
            if source.binding.is_some() {
                source.binding = None;
                self.failed = true;
            } else if &source.read == read {
                source.binding = Some(binding);
            } else { self.failed = true; }
            return;
        }

        let slot = self.slot(key);
        match std::mem::replace(slot, RegistrationSlot::Ambiguous) {
            RegistrationSlot::Vacant => {
                *slot = RegistrationSlot::Pending(read.clone(), binding);
                self.pending += 1;
            }
            RegistrationSlot::Source(index) if &sources[index].read == read => {
                sources[index].binding = Some(binding);
                *slot = RegistrationSlot::Bound(index);
            }
            RegistrationSlot::Bound(index) => {
                sources[index].binding = None;
                self.failed = true;
            }
            _ => self.failed = true,
        }
    }

    #[cfg(test)]
    fn claim(&mut self, sources: &mut [MountedScrollSource], owner: EntityId,
        read: Option<&StateRead>, binding: MountedScrollBinding,
    ) {
        self.claim_with_previous(sources, owner, read, binding, None);
    }

    /// Drop capture scratch without disturbing a borrowed live directory.
    /// Capture admission and identity coverage are separate guarantees.
    fn finish(&mut self) -> (bool, MountedStateRoutes) {
        let exact = !self.failed && self.pending == 0;
        let routes = std::mem::take(&mut self.routes);
        *self = Self::default();
        (exact, routes)
    }
}

// Paging is admitted only for large streams with bounded source edits.
// Do not promote stable compact frames or tail-only growth/shrink.
const MIN_PAGED_SOURCES: usize = 128;
const SOURCE_EDIT_BUDGET: usize = 32;
const SOURCE_GAP_LIMIT: usize = 8;

type SourceGap = (Range<usize>, Range<usize>);

/// Discover ordered retained runs without a second identity map. Source
/// identity here is route membership; new listener/read/binding payloads
/// are always supplied by the candidate, even for retained physical slots.
fn source_gaps(old: MountedSourceView<'_>, next: &[MountedScrollSource])
    -> Option<SmallVec<[SourceGap; 2]>>
{
    let mut gaps = SmallVec::<[SourceGap; 2]>::new();
    let mut a = 0;
    let mut b = 0;
    let mut budget = SOURCE_EDIT_BUDGET;
    while a < old.len() || b < next.len() {
        let common = old.range(a..old.len()).zip(&next[b..])
            .take_while(|(left, right)| left.read.id() == right.read.id()).count();
        a += common;
        b += common;
        if a == old.len() && b == next.len() { break; }
        if gaps.len() == SOURCE_GAP_LIMIT { return None; }
        let old_left = old.len() - a;
        let new_left = next.len() - b;
        let mut alignment = None;
        // Search only a bounded local gap. A matching state at its far
        // edge is enough for correctness; ambiguous/dense edits may
        // consume more budget and fall back to the compact stream.
        'search: for cost in 1..=budget {
            for removed in 0..=cost.min(old_left) {
                let entered = cost - removed;
                if entered > new_left { continue; }
                let aligned = match (old.get(a + removed), next.get(b + entered)) {
                    (Some(left), Some(right)) => left.read.id() == right.read.id(),
                    (None, None) => true,
                    _ => false,
                };
                if aligned {
                    alignment = Some((removed, entered, cost));
                    break 'search;
                }
            }
        }
        let (removed, entered, cost) = alignment?;
        gaps.push((a..a + removed, b..b + entered));
        a += removed;
        b += entered;
        budget -= cost;
    }
    Some(gaps)
}

type SourceRouteEdits = SmallVec<[(usize, usize); 8]>;

fn prepare_source_route_delta(
    old: &RecordPages<MountedScrollSource>, entering: &RecordPages<MountedScrollSource>,
    plan: &RecordSplicePlan, owners: &RecordOwnerSplice<'_, MountedScrollSource>,
) -> Option<(SourceRouteEdits, SourceRouteEdits)> {
    let mut removed = SmallVec::<[(usize, usize); 8]>::new();
    let mut added = SmallVec::<[(usize, usize); 8]>::new();
    for range in plan.edited_ranges(false) {
        for (offset, source) in old.range(range.clone()).enumerate() {
            removed.push((source.read.id(), native_route_word(old.identity(range.start + offset)?)?));
        }
    }
    for cut in owners.relocated_ranges(0..old.len()) {
        let target = plan.retained_range(cut.clone())?;
        for (offset, source) in old.range(cut.clone()).enumerate() {
            let id = source.read.id();
            removed.push((id, native_route_word(old.identity(cut.start + offset)?)?));
            added.push((id, native_route_word(owners.destination_identity(old, target.start + offset)?)?));
        }
    }
    for range in plan.edited_ranges(true).filter(|range| !range.is_empty()) {
        let target = plan.replacement_span(range.clone())?;
        for (offset, source) in entering.range(range).enumerate() {
            added.push((source.read.id(), native_route_word(owners.destination_identity(old, target.start + offset)?)?));
        }
    }

    Some((removed, added))
}

/// Sparse index over the committed mounted sources, not a second source
/// registry. Small windows keep the existing allocation-free epoch path.
#[derive(Default)]
pub(super) struct MountedScrollRouting {
    index: MountedStateRoutes,
    index_authenticated: bool,
    cursor: Option<StateMutationCursor>,
    // Persistent dirty state identities; ordinal projection is call-local.
    dirty_states: SmallVec<[usize; 4]>,
    validation: StateReadValidation,
    exact_bindings: bool,
    // A frame without a capture claim owns no mounted bindings. Its
    // source records can survive a complete unbound replay unchanged.
    unclaimed: bool,
    // Exact count of claims in the committed frame, meaningful only
    // while exact_bindings is true. No second owner directory.
    bound_count: usize,
    // Test-only observation of the actual publication decision. Native
    // page adoption on the concrete fallback can also preserve pointers,
    // so pointer equality is not a reliable deferred-admission metric.
    #[cfg(test)]
    last_replay_adopted: bool,
}

impl MountedScrollRouting {
    const SPARSE_THRESHOLD: usize = 16;

    pub(super) fn reset_frame(&mut self, source_count: usize) {
        self.reset_frame_observation(source_count, false);
        self.bound_count = 0;
        self.unclaimed = false;
    }

    fn can_defer_bound(&self, sources: MountedSourceView<'_>) -> bool {
        self.exact_bindings && self.index_authenticated
            && self.index.len == sources.len() && sources.len() >= Self::SPARSE_THRESHOLD
    }

    fn reset_frame_observation(&mut self, source_count: usize, preserve_cursor: bool) {
        // An ordinary frame invalidates observations, not necessarily
        // source ordinals. A certified registration may keep both.
        if source_count < Self::SPARSE_THRESHOLD {
            // A small or empty frame has no sparse-reader directory.
            // Release all retired hash and shared-group allocations.
            self.index = Default::default();
        } else if self.index.len != source_count {
            self.index.clear();
        }
        self.index_authenticated = false;
        self.exact_bindings = false;
        if !preserve_cursor {
            self.cursor = None;
            self.dirty_states.clear();
        }
        // Dirty identities do not move with source ranks. Retired states
        // are pruned against the adopted directory during the next poll.
        self.validation = Default::default();
        // Keep ordinary frame churn allocation-free, but release capacity
        // inherited from a much larger previous page.
        let target = source_count.max(Self::SPARSE_THRESHOLD);
        self.index.trim(target);
        if self.dirty_states.capacity() > target.saturating_mul(4) {
            self.dirty_states.shrink_to_fit();
        }
    }

    pub(super) fn commit_frame(&mut self, source_count: usize, exact: bool) {
        self.reset_frame(source_count);
        self.exact_bindings = exact;
    }

    pub(super) fn reusable_routes<'a>(&'a self, sources: MountedSourceView<'a>)
        -> Option<PreviousMountedRoutes<'a>>
    {
        (self.index_authenticated && self.index.len == sources.len()
            && sources.len() >= Self::SPARSE_THRESHOLD)
            .then_some((&self.index, sources, self.cursor))
    }

    /// Full-frame publication owns both streams exclusively. The build
    /// frame is always compact; adopt the previous physical pages only
    /// after a complete bounded edit plan and route repair are prepared.
    pub(super) fn commit_source_storage(
        &mut self, current: &mut MountedSourceStorage,
        registration: &mut MountedScrollRegistration,
        previous: &mut MountedSourceStorage,
    ) {
        #[cfg(test)]
        { self.last_replay_adopted = false; }
        let old_len = previous.len();
        if registration.has_deferred_sources() {
            if (self.unclaimed || self.can_defer_bound(previous.view()))
                && !registration.active && !registration.failed
                && self.adopt_replayed_sources(previous, current.compact_mut(), registration).is_some()
            {
                #[cfg(test)]
                { self.last_replay_adopted = true; }
                std::mem::swap(current, previous);
                return;
            }
            registration.materialize_replay_prefix(previous.view(), current.compact_mut(),
                self.reusable_routes(previous.view()));
        }
        let unclaimed = !registration.active;
        let claims = registration.claims;
        let was_paged = previous.view().paged();
        let new_len = current.len();
        let certified_tail_only = registration.borrowing && registration.observed == new_len
            && registration.changes.iter().all(|change| change.ordinal >= old_len);
        if usize::BITS >= 64 && old_len >= MIN_PAGED_SOURCES && new_len >= MIN_PAGED_SOURCES
            && (was_paged || (old_len != new_len && !certified_tail_only))
        {
            let next = current.compact_mut();
            // A complete borrowed directory with identical membership
            // already certified every rank; no additional gap discovery.
            let gaps = if was_paged && registration.borrowing && registration.observed == new_len
                && registration.changes.is_empty() && old_len == new_len
            {
                Some(SmallVec::new())
            } else {
                source_gaps(previous.view(), next)
            };
            if let Some(gaps) = gaps {
                let shifted = gaps.iter().any(|(old, new)| old.len() != new.len()
                    && old.end < old_len && new.end < new_len);
                if (was_paged || shifted) && self.adopt_native_sources(
                    previous.promote(), next, registration, &gaps, was_paged,
                ).is_some() {
                    // Move the owning directory itself, not its records.
                    // The retired frame receives the recyclable build Vec.
                    std::mem::swap(current, previous);
                    self.unclaimed = unclaimed;
                    self.bound_count = if self.exact_bindings { claims } else { 0 };
                    return;
                }
            }
        }

        if let MountedSourceStorage::Compact(old) = previous {
            self.commit_registration_from(new_len, registration, old);
        } else {
            // Native route keys cannot be reinterpreted as ordinals.
            // Dense edits or shrinking below the threshold discard the
            // paged directory and use the authenticated compact build.
            let complete = !registration.active || registration.observed == new_len;
            let (exact, routes) = registration.finish();
            self.index = routes;
            self.commit_frame(new_len, exact && complete);
            self.index_authenticated = new_len >= Self::SPARSE_THRESHOLD
                && self.index.len == new_len;
        }
        self.unclaimed = unclaimed;
        self.bound_count = if self.exact_bindings { claims } else { 0 };
    }

    /// Adopt the actual certified replay stream, not a reconstructed
    /// candidate. Complete coverage has no record work at all. For
    /// sparse retirement, repair only the authoritative old gaps/cuts.
    fn adopt_replayed_sources(
        &mut self, old: &mut MountedSourceStorage, entering: &mut Vec<MountedScrollSource>,
        registration: &mut MountedScrollRegistration,
    ) -> Option<()> {
        let end = registration.replay_prefix;
        let old_len = old.len();
        if end > old_len || end == 0 || entering.len() != registration.replay_entering { return None; }
        let mut edits = SmallVec::<[SourceGap; 2]>::new();
        edits.extend(registration.replay_edits.iter().cloned());
        let sealed = registration.sealed_entering();
        if end < old_len || sealed < entering.len() {
            edits.push((end..old_len, sealed..entering.len()));
        }
        let retired = registration.retired_count().checked_add(old_len - end)?;
        let changed = !edits.is_empty();
        let new_len = old_len.checked_sub(retired)?.checked_add(entering.len())?;
        if changed && (retired.checked_add(entering.len())? > SOURCE_EDIT_BUDGET
            || edits.len() > SOURCE_GAP_LIMIT || !self.index_authenticated || self.index.len != old_len
            || new_len < (if old.view().paged() { MIN_PAGED_SOURCES } else { Self::SPARSE_THRESHOLD }))
        { return None; }
        // Native middle edits require existing paged ownership. Compact
        // storage retains the simple suffix-only path and ordinary fallback.
        if !old.view().paged() && !registration.replay_edits.is_empty() { return None; }
        if entering.iter().any(|source| source.binding.is_some() || self.index.slot(source.read.id()).is_some()) {
            return None;
        }
        let plan = RecordSplicePlan::new(old_len, entering.len(), &edits)?;
        if plan.len() != new_len { return None; }

        // Stable claims were authenticated at admission. Certify their
        // coverage a word at a time, without rereading source payloads.
        let retired_bound = if self.unclaimed { 0 } else {
            edits.iter().map(|(range, _)| old.view().range(range.clone())
                .filter(|source| source.binding.is_some()).count()).sum()
        };
        let expected = self.bound_count.checked_sub(retired_bound)?;
        let stable_count = registration.stable_claims.certify(end, &edits)?;
        if !registration.replay_claims.is_sorted_by_key(|(rank, _)| *rank) {
            registration.replay_claims.sort_unstable_by_key(|(rank, _)| *rank);
        }
        if registration.replay_claims.windows(2).any(|pair| pair[0].0 == pair[1].0) { return None; }
        let mut covered = stable_count;
        let mut changes = SmallVec::<[(usize, Option<MountedScrollBinding>); 2]>::new();
        for &(rank, binding) in &registration.replay_claims {
            if registration.stable_claims.contains(rank) { return None; }
            plan.retained_range(rank..rank.checked_add(1)?)?;
            let source = old.get(rank)?;
            covered += usize::from(source.binding.is_some());
            changes.push((old.view().route_key(rank)?, Some(binding)));
        }
        let mut missing = expected.checked_sub(covered)?;
        if missing != 0 {
            if missing > SOURCE_EDIT_BUDGET { return None; }
            // The committed count proves when every missing binding has
            // been found. Probe only bounded uncovered retained records.
            // Never scan an arbitrarily large unclaimed sparse stream.
            let mut probes = 0;
            let mut start = 0;
            for (gap, _) in edits.iter().chain(std::iter::once(&(old_len..old_len, 0..0))) {
                for rank in registration.stable_claims.unclaimed(start..gap.start) {
                    if registration.replay_claims.binary_search_by_key(&rank, |(rank, _)| *rank).is_ok() {
                        continue;
                    }
                    if probes == SOURCE_EDIT_BUDGET { return None; }
                    probes += 1;
                    if old.get(rank)?.binding.is_some() {
                        plan.retained_range(rank..rank.checked_add(1)?)?;
                        changes.push((old.view().route_key(rank)?, None));
                        missing -= 1;
                        if missing == 0 { break; }
                    }
                }
                if missing == 0 { break; }
                start = gap.end;
            }
            if missing != 0 { return None; }
        }

        // New claims use only the bounded entering stream. Require one
        // occurrence of the state for the claimed owner.
        // No permanent directory or scan of stable sources is needed.
        let mut entering_bindings = SmallVec::<[(usize, MountedScrollBinding); 2]>::new();
        for (owner, read, binding) in &registration.entering_claims {
            let mut hits = entering.iter().enumerate()
                .filter(|(_, source)| source.read.id() == read.id() && source.owner == *owner);
            let (rank, source) = hits.next()?;
            if hits.next().is_some() || &source.read != read
                || entering_bindings.iter().any(|(previous, _)| *previous == rank)
            { return None; }
            entering_bindings.push((rank, *binding));
        }
        let claim_count = stable_count.checked_add(registration.replay_claims.len())?
            .checked_add(entering_bindings.len())?;
        let mut entering_dirty = SmallVec::<[usize; 4]>::new();
        if self.cursor.is_some() {
            for source in entering.iter() {
                if !source.unchanged() { entering_dirty.push(source.read.id()); }
            }
        }

        if changed {
            match old {
                MountedSourceStorage::Compact(sources) => {
                    // All changes are a single suffix edit.
                    for &(rank, binding) in &changes { sources[rank].binding = binding; }
                    for (offset, source) in sources[end..].iter().enumerate() {
                        self.index.remove(source.read.id(), end + offset);
                    }
                    sources.truncate(end);
                    for (rank, binding) in entering_bindings { entering[rank].binding = Some(binding); }
                    for (offset, source) in entering.iter().enumerate() {
                        self.index.insert(source.read.id(), end + offset);
                    }
                    sources.append(entering);
                }
                MountedSourceStorage::Paged(sources) => {
                    if registration.replay_edits.is_empty() && entering.is_empty() {
                        // A pure tail retirement preserves surviving slot IDs.
                        let mut removed = SmallVec::<[(usize, usize); 8]>::new();
                        for (offset, source) in sources.range(end..old_len).enumerate() {
                            removed.push((source.read.id(), native_route_word(sources.identity(end + offset)?)?));
                        }
                        publish_paged_bindings(sources, &changes);
                        for (id, key) in removed { self.index.remove(id, key); }
                        sources.truncate(end);
                    } else {
                        let mut scratch: RecordPages<_> = entering.iter().cloned().collect();
                        let owners = RecordOwnerSplice::prepare(&plan, sources, &scratch)?;
                        let (removed, added) = prepare_source_route_delta(sources, &scratch, &plan, &owners)?;
                        for (rank, binding) in entering_bindings { scratch[rank].binding = Some(binding); }
                        // All fallible preparation precedes owner publication.
                        publish_paged_bindings(sources, &changes);
                        for (id, key) in removed { self.index.remove(id, key); }
                        for (id, key) in added { self.index.insert(id, key); }
                        let retired = owners.adopt(sources, &mut scratch);
                        drop(retired);
                        entering.clear();
                    }
                }
            }
            self.dirty_states.extend(entering_dirty);
            if !self.dirty_states.is_empty() {
                self.dirty_states.sort_unstable();
                self.dirty_states.dedup();
            }
        } else {
            match old {
                MountedSourceStorage::Compact(sources) => {
                    for (rank, binding) in changes { sources[rank].binding = binding; }
                }
                MountedSourceStorage::Paged(sources) => publish_paged_bindings(sources, &changes),
            }
        }
        let (exact, _) = registration.finish();
        if changed {
            self.reset_frame_observation(new_len, true);
            self.index_authenticated = true;
        }
        self.exact_bindings = exact;
        self.bound_count = claim_count;
        self.unclaimed = claim_count == 0;
        Some(())
    }

    fn adopt_native_sources(
        &mut self, old: &mut RecordPages<MountedScrollSource>, next: &mut [MountedScrollSource],
        registration: &mut MountedScrollRegistration, gaps: &[SourceGap],
        was_paged: bool,
    ) -> Option<()> {
        // Only entering payloads are copied to scratch pages. The
        // candidate Vec also holds the authoritative refreshed metadata.
        let mut entering = RecordPages::default();
        let mut edits = SmallVec::<[SourceGap; 2]>::new();
        for (old_range, new_range) in gaps {
            let start = entering.len();
            entering.extend(next[new_range.clone()].iter().cloned());
            edits.push((old_range.clone(), start..entering.len()));
        }
        let plan = RecordSplicePlan::new(old.len(), entering.len(), &edits)?;
        if plan.len() != next.len() { return None; }
        let owners = RecordOwnerSplice::prepare(&plan, old, &entering)?;
        let rebuild = !was_paged || !self.index_authenticated || self.index.len != old.len();
        if rebuild && (0..old.len()).any(|rank| old.identity(rank).and_then(native_route_word).is_none()) {
            return None;
        }
        let (removed, added) = prepare_source_route_delta(old, &entering, &plan, &owners)?;

        // All fallible identity resolution is complete. No duplicate
        // persistent index is needed: replace its representation once
        // on promotion, then repair only retired/cut/entering routes.
        if rebuild {
            self.index.clear();
            for (rank, source) in old.iter().enumerate() {
                let key = native_route_word(old.identity(rank).expect("native source")).expect("representable source");
                self.index.insert(source.read.id(), key);
            }
        }
        for (id, key) in removed { self.index.remove(id, key); }
        for (id, key) in added { self.index.insert(id, key); }
        let mut position = 0;
        plan.visit_ranges(|source, range| {
            let end = position + range.len();
            if matches!(source, SpliceSource::Retained) {
                // Fresh and overlapping replay may change metadata.
                // The source owner survives; identical fields stay put.
                old.refresh_range(range, &mut next[position..end], MountedScrollSource::refresh_from);
            }
            position = end;
        });
        let retired = owners.adopt(old, &mut entering);
        debug_assert_eq!(old.len(), next.len());
        debug_assert_eq!(self.index.len, next.len());
        // Candidate observation is still required. A rejected/dense
        // registration loses its cursor even if page adoption succeeds.
        let complete = !registration.active || registration.observed == next.len();
        let preserve_cursor = !rebuild && complete && registration.borrowing
            && registration.cursor.is_some() && registration.cursor == self.cursor
            && !registration.failed && registration.pending == 0;
        if preserve_cursor {
            self.dirty_states.extend_from_slice(&registration.dirty_states);
            self.dirty_states.sort_unstable();
            self.dirty_states.dedup();
        }
        let (exact, _) = registration.finish();
        self.reset_frame_observation(old.len(), preserve_cursor);
        self.exact_bindings = exact && complete;
        self.index_authenticated = true;
        drop(retired);
        Some(())
    }

    #[cfg(test)]
    fn commit_registration(&mut self, source_count: usize,
        registration: &mut MountedScrollRegistration,
    ) {
        self.commit_registration_from(source_count, registration, &[]);
    }

    pub(super) fn commit_registration_from(&mut self, source_count: usize,
        registration: &mut MountedScrollRegistration, previous: &[MountedScrollSource],
    ) {
        let complete = !registration.active || registration.observed == source_count;
        let borrowed = registration.borrowing && complete && self.index_authenticated
            && source_count >= Self::SPARSE_THRESHOLD;
        let retired = self.index.len.saturating_sub(source_count);
        let reuse = borrowed && registration.changes.is_empty() && self.index.len == source_count;
        let delta = borrowed && previous.len() == self.index.len
            && retired + registration.changes.len() <= ROUTE_DELTA_LIMIT;
        if delta && !reuse {
            // All candidate ordinals were authenticated during build.
            // Only now, after the frame swap, mutate the live directory.
            // Remove first so swaps and shared-to-single transitions
            // never create a duplicate occurrence.
            for ordinal in (source_count..previous.len()).rev() {
                self.index.remove(previous[ordinal].read.id(), ordinal);
            }
            for change in &registration.changes {
                if let Some(old) = change.old_id() {
                    self.index.remove(old, change.ordinal);
                }
            }
            for change in &registration.changes {
                self.index.insert(change.new, change.ordinal);
            }
            debug_assert_eq!(self.index.len, source_count);
        }
        // Directory identity and read-version coverage are independent.
        // Keep the old cursor only when every candidate read was observed
        // against that same cursor. Pending dirty identities survive
        // reordering; the next poll filters the current occurrences.
        let preserve_cursor = (reuse || delta)
            && registration.cursor.is_some()
            && registration.cursor == self.cursor
            && !registration.failed
            && registration.pending == 0;
        if preserve_cursor && !registration.dirty_states.is_empty() {
            self.dirty_states.extend_from_slice(&registration.dirty_states);
            self.dirty_states.sort_unstable();
            self.dirty_states.dedup();
        }
        let (exact, routes) = registration.finish();
        let adopt = source_count >= Self::SPARSE_THRESHOLD && routes.len == source_count;
        if adopt { self.index = routes; }
        // A rejected borrowed candidate may have equal cardinality
        // but different identities. Leave it unauthenticated for poll.
        if preserve_cursor {
            self.reset_frame_observation(source_count, true);
            self.exact_bindings = exact && complete;
        } else {
            self.commit_frame(source_count, exact && complete);
        }
        self.index_authenticated = reuse || delta || adopt;
    }

    pub(super) fn exact_bindings(&self) -> bool {
        self.exact_bindings
    }

    /// Called only after the placement transaction accounts for every
    /// changed source and replaces its snapshot. The identity index remains
    /// valid and later mutations still appear after the prepared cursor.
    pub(super) fn acknowledge_all(&mut self) {
        self.dirty_states.clear();
        self.validation = Default::default();
    }

    /// Project only dirty state buckets through the current committed
    /// directory. Multiple reads of the same state may have different
    /// versions, so status is checked per occurrence, not per bucket.
    fn visit_dirty_states<'a>(
        &mut self, sources: MountedSourceView<'a>,
        mut visit: impl FnMut(usize, &'a MountedScrollSource, StateReadStatus),
    ) {
        let index = &self.index;
        self.dirty_states.retain(|id| {
            let mut dirty = false;
            for &key in index.get(*id) {
                let (ordinal, source) = sources.resolve_route(key).expect("authenticated mounted route");
                let status = source.read.status();
                if status != StateReadStatus::Unchanged {
                    dirty = true;
                    visit(ordinal, source, status);
                }
            }
            dirty
        });
    }

    /// Visit invalid reads without persisting absolute source ordinals
    /// or building a second dirty-index array. The order is unspecified;
    /// consumers requiring listener order sort only their actual hits.
    pub(super) fn visit_changed<'a>(
        &mut self, sources: MountedSourceView<'a>,
        mut visit: impl FnMut(usize, &'a MountedScrollSource, StateReadStatus),
    ) {
        if sources.len() < Self::SPARSE_THRESHOLD {
            self.dirty_states.clear();
            self.validation.poll(
                sources.iter().enumerate().map(|(index, source)| (index, &source.read)),
                |index, status| visit(index, sources.get(index).expect("mounted source"), status),
            );
            return;
        }

        if let Some(cursor) = self.cursor {
            let index = &self.index;
            let dirty = &mut self.dirty_states;
            let before = dirty.len();
            if let Some(next) = cursor.visit_since(sources.len() / 2, |id| {
                // Deduplicate the bounded journal before expanding a
                // shared state into potentially thousands of occurrences.
                if dirty.last() != Some(&id) && index.slot(id).is_some() {
                    dirty.push(id);
                }
            }) {
                self.cursor = Some(next);
                if dirty.len() != before {
                    dirty.sort_unstable();
                    dirty.dedup();
                }
                self.visit_dirty_states(sources, visit);
                return;
            }
        }

        self.dirty_states.clear();
        // Do not emit any hit from an unauthenticated directory. Validate
        // every occurrence before projecting dirty identities.
        if !self.index_authenticated && !self.index.is_empty() {
            let dirty = &mut self.dirty_states;
            let valid = self.index.len == sources.len() && self.index.iter().all(|(id, key)| {
                let Some((_, source)) = sources.resolve_route(key) else { return false; };
                if source.read.id() != id { return false; }
                if !source.unchanged() && dirty.last() != Some(&id) { dirty.push(id); }
                true
            });
            if valid {
                // All occurrences of a bucket are contiguous in iter().
                self.index_authenticated = true;
                self.cursor = Some(StateMutationCursor::current());
                self.visit_dirty_states(sources, visit);
                return;
            }
            self.index.clear();
            self.dirty_states.clear();
        }

        // Initial observation, changed membership or journal overflow:
        // fuse the authoritative status scan with lazy directory creation.
        let build = self.index.is_empty();
        for (ordinal, source) in sources.iter().enumerate() {
            let id = source.read.id();
            if build { self.index.insert(id, sources.route_key(ordinal).expect("representable mounted identity")); }
            let status = source.read.status();
            if status != StateReadStatus::Unchanged {
                if self.dirty_states.last() != Some(&id) {
                    self.dirty_states.push(id);
                }
                visit(ordinal, source, status);
            }
        }
        self.dirty_states.sort_unstable();
        self.dirty_states.dedup();
        self.index_authenticated = true;
        self.cursor = Some(StateMutationCursor::current());
    }

    #[cfg(test)]
    fn changed_indices(&mut self, sources: &[MountedScrollSource]) -> SmallVec<[usize; 4]> {
        let mut dirty = SmallVec::new();
        self.visit_changed(MountedSourceView::Compact(sources), |ordinal, _, _| dirty.push(ordinal));
        dirty.sort_unstable();
        dirty
    }
}

/// Locate a source range using the owning callback directory. Multiple
/// states can share one callback; lower bounds preserve every occurrence.
pub(super) fn mounted_source_range(
    sources: MountedSourceView<'_>, mouse: &MouseListenerStore,
    listeners: std::ops::Range<usize>,
) -> Option<std::ops::Range<usize>> {
    if listeners.start > listeners.end || listeners.end > mouse.len() { return None; }
    fn lower(sources: MountedSourceView<'_>, mouse: &MouseListenerStore, rank: usize) -> Option<usize> {
        let mut lo = 0;
        let mut hi = sources.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if sources.get(mid)?.listener_position(mouse)? < rank { lo = mid + 1; }
            else { hi = mid; }
        }
        Some(lo)
    }
    let start = lower(sources, mouse, listeners.start)?;
    let end = if listeners.is_empty() { start } else { lower(sources, mouse, listeners.end)? };
    Some(start..end)
}

/// Materialize only a selected source run. Retained native callback
/// identities need no listener-position query or rebasing.
fn materialize_scroll_replay(
    source: MountedSourceView<'_>, old_mouse: &MouseListenerStore,
    target: &mut Vec<MountedScrollSource>, source_range: Range<usize>,
    listeners: Range<usize>, identity: ReplayMouseIdentity,
) {
    match identity {
        ReplayMouseIdentity::Retained => target.extend(source.range(source_range).cloned()),
        ReplayMouseIdentity::Fresh(first) => target.extend(source.range(source_range).map(|entry| {
            let old = entry.listener_position(old_mouse).expect("committed mounted listener");
            MountedScrollSource { listener: MountedListener::Native(first.advance(old - listeners.start)),
                owner: entry.owner, read: entry.read.clone(), binding: entry.binding }
        })),
    }
}

#[cfg(test)]
fn replay_scroll_sources(
    source: MountedSourceView<'_>, old_mouse: &MouseListenerStore,
    target: &mut Vec<MountedScrollSource>, new_mouse: &mut MouseListenerStore,
    listeners: Range<usize>,
) {
    if source.is_empty() || listeners.is_empty() { return; }
    let range = mounted_source_range(source, old_mouse, listeners.clone())
        .expect("committed mounted listener coverage");
    if range.is_empty() { return; }
    let first = new_mouse.next_occurrence();
    materialize_scroll_replay(source, old_mouse, target, range, listeners, ReplayMouseIdentity::Fresh(first));
}

#[cfg(test)]
fn carry_scroll_sources(
    source: &[MountedScrollSource], target: &mut Vec<MountedScrollSource>,
    listeners: std::ops::Range<usize>, target_start: usize,
) {
    let position = |entry: &MountedScrollSource| match entry.listener {
        MountedListener::Fixture(index) => index,
        MountedListener::Native(_) => unreachable!("positional fixture"),
    };
    let start = source.partition_point(|entry| position(entry) < listeners.start);
    let end = source.partition_point(|entry| position(entry) < listeners.end);
    target.extend(source[start..end].iter().map(|entry| MountedScrollSource {
        listener: MountedListener::Fixture(target_start + (position(entry) - listeners.start)),
        owner: entry.owner, read: entry.read.clone(), binding: entry.binding,
    }));
}

impl Window {
    /// Read the pending mounted identities through the committed frame's
    /// existing mutation cursor, including any unacknowledged changes.
    pub(super) fn changed_mounted_scroll_sources(&self) -> SmallVec<[(usize, &MountedScrollSource); 4]> {
        let sources = &self.rendered_frame.mounted_scroll_sources;
        let mut changed = SmallVec::new();
        self.mounted_scroll_routing.borrow_mut().visit_changed(sources.view(), |index, source, _| {
            changed.push((index, source));
        });
        changed.sort_unstable_by_key(|(index, _)| *index);
        changed
    }

    /// Replay the callback range and its mounted sources together. The
    /// old frame stays authoritative until the final publication lease.
    pub(super) fn replay_mounted_mouse(&mut self, listeners: Range<usize>) {
        let old = &self.rendered_frame;
        let next = &mut self.next_frame;
        let source = old.mounted_scroll_sources.view();
        let range = if source.is_empty() || listeners.is_empty() { 0..0 } else {
            mounted_source_range(source, &old.mouse_listeners, listeners.clone())
                .expect("committed mounted listener coverage")
        };
        if range.is_empty() {
            // Non-mounted replay keeps the compact callback build path;
            // avoid introducing tiny retained pages in unrelated views.
            next.mouse_listeners.share(&old.mouse_listeners, listeners);
            return;
        }
        let identity = next.mouse_listeners.share_replay(&old.mouse_listeners, listeners.clone());

        let routing = self.mounted_scroll_routing.get_mut();
        if matches!(identity, ReplayMouseIdentity::Retained)
            && (routing.unclaimed || routing.can_defer_bound(source))
            && source.len() >= MountedScrollRouting::SPARSE_THRESHOLD
            && next.mounted_scroll_registration.defer_replay_range(
                &range, next.mounted_scroll_sources.len(), source.paged() && routing.index_authenticated,
            )
        {
            return;
        }

        next.mounted_scroll_registration.materialize_replay_prefix(source,
            next.mounted_scroll_sources.compact_mut(), routing.reusable_routes(source));
        let start = next.mounted_scroll_sources.len();
        materialize_scroll_replay(source, &old.mouse_listeners, next.mounted_scroll_sources.compact_mut(),
            range, listeners, identity);
        let previous = routing.reusable_routes(source);
        next.mounted_scroll_registration.appended_with_previous(
            next.mounted_scroll_sources.compact_mut(), start, previous,
        );
    }

    /// Capture admission can authenticate against the old native route
    /// before or after the retained listener range is visited. Coverage
    /// is checked at publication; fallback replays claims into the normal
    /// registration path without trusting carried binding fields.
    pub(super) fn claim_mounted_scroll(&mut self, owner: EntityId, read: Option<&StateRead>,
        binding: MountedScrollBinding, overwritten: bool,
    ) {
        let old = self.rendered_frame.mounted_scroll_sources.view();
        let frame = &mut self.next_frame;
        let routing = self.mounted_scroll_routing.get_mut();
        if overwritten { frame.mounted_scroll_registration.invalidate(); }
        let registration = &mut frame.mounted_scroll_registration;
        let entering_len = frame.mounted_scroll_sources.len();
        if entering_len == registration.replay_entering && routing.can_defer_bound(old)
            && (registration.defer_capture_claim(old, &routing.index, owner, read, binding)
                || registration.defer_entering_claim(old, &routing.index, entering_len, owner, read, binding))
        {
            return;
        }
        let previous = routing.reusable_routes(old);
        frame.mounted_scroll_registration.materialize_replay_prefix(old,
            frame.mounted_scroll_sources.compact_mut(), previous);
        frame.mounted_scroll_registration.claim_with_previous(frame.mounted_scroll_sources.compact_mut(),
            owner, read, binding, previous);
    }

    /// Register immediately before the native wheel listener is appended.
    /// Its committed snapshot survives whole-view and deferred paint replay.
    pub(crate) fn watch_mounted_scroll(&mut self, owner: EntityId, version: &StateVersion) {
        let old = self.rendered_frame.mounted_scroll_sources.view();
        let routing = self.mounted_scroll_routing.get_mut();
        let frame = &mut self.next_frame;
        let listener = frame.mouse_listeners.next_occurrence();
        let source = MountedScrollSource::new_native(listener, owner, version);
        let registration = &mut frame.mounted_scroll_registration;
        let previous = routing.reusable_routes(old);
        if previous.is_some() && (routing.unclaimed || routing.can_defer_bound(old))
            && registration.can_defer_entering(old, frame.mounted_scroll_sources.len())
            && registration.retired_count() + frame.mounted_scroll_sources.len() < SOURCE_EDIT_BUDGET
            && routing.index.slot(source.read.id()).is_none()
        {
            registration.replay_entering += 1;
            frame.mounted_scroll_sources.push(source);
            return;
        }
        registration.materialize_replay_prefix(old, frame.mounted_scroll_sources.compact_mut(), previous);
        let start = frame.mounted_scroll_sources.len();
        frame.mounted_scroll_sources.push(source);
        registration.appended_with_previous(frame.mounted_scroll_sources.compact_mut(), start, previous);
    }

    /// Scrolling is window-owned state, not a write to an application entity.
    /// Real model writes or user notifications still travel through App.
    pub(crate) fn invalidate_native_scroll(&mut self, owner: EntityId) {
        self.record_frame_request_reason(super::state::FrameRequestReason::Input);
        if self.invalidator.invalidate_scroll_views(std::iter::once(owner)) {
            self.schedule_dirty_frame();
        }
    }

    /// Poll mounted sources and actual Render reads at existing frame boundaries.
    /// No timer, new platform event, strong handle ownership or Notify effect.
    pub(crate) fn invalidate_scroll_reads(&mut self) {
        if !self.invalidator.not_drawing() {
            return;
        }
        let generation = state_generation();
        if self.checked_scroll_generation == Some(generation) {
            return;
        }
        self.checked_scroll_generation = Some(generation);
        let mut scrolled = smallvec::SmallVec::<[(usize, EntityId); 4]>::new();
        {
            let sources = &self.rendered_frame.mounted_scroll_sources;
            let mut routing = self.mounted_scroll_routing.borrow_mut();
            routing.visit_changed(sources.view(), |ordinal, source, status| {
                if status != StateReadStatus::Changed { return; }
                if let Some((first, _)) = scrolled.iter_mut().find(|(_, owner)| *owner == source.owner) {
                    *first = (*first).min(ordinal);
                } else {
                    scrolled.push((ordinal, source.owner));
                }
            });
        }
        // Preserve the old first-listener ordering without constructing
        // a transient array of every dirty source or rechecking its read.
        scrolled.sort_unstable_by_key(|(first, _)| *first);
        self.invalidator.invalidate_scroll_views(scrolled.into_iter().map(|(_, owner)| owner));
        let mut changed = smallvec::SmallVec::<[EntityId; 4]>::new();
        if self.invalidator.changed_state_owners(&mut changed) {
            self.invalidator.set_dirty(true);
        } else {
            self.invalidator.invalidate_dependent_views(changed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AppDependencies;

    #[test]
    fn reads_keep_earliest_version_and_do_not_own_state() {
        let state = StateVersion::default();
        let mut dependencies = AppDependencies::default();
        let scope = dependencies.begin_state_reads();
        state.read();
        state.bump();
        state.read();
        drop(scope);
        let sets = dependencies.into_sets();
        let reads = &sets[&None].states;
        assert_eq!(reads.len(), 1);
        assert_eq!(reads[0].status(), StateReadStatus::Changed);
        drop(state);
        assert_eq!(reads[0].status(), StateReadStatus::Dead);
    }

    #[test]
    fn offset_only_bumps_on_change() {
        let state = ScrollOffset::default();
        let mut dependencies = AppDependencies::default();
        let scope = dependencies.begin_state_reads();
        state.version.read();
        *state.borrow_mut() = Point::default();
        drop(scope);
        let sets = dependencies.into_sets();
        let reads = &sets[&None].states;
        assert_eq!(reads[0].status(), StateReadStatus::Unchanged);
        state.borrow_mut().y = crate::px(10.);
        assert_eq!(reads[0].status(), StateReadStatus::Changed);
    }

    #[test]
    fn boundary_mounted_source_matches_identity_and_relocated_listener() {
        let state = StateVersion::placement();
        let other = StateVersion::placement();
        let owner = EntityId::from(1);
        let original = MountedScrollSource::new(4, owner, &state);
        let plan = super::super::RecordSplicePlan::new(6, 2, &[(1..2, 0..2)]).unwrap();
        assert!(MountedScrollSource::new(5, owner, &state).matches_relocated(&original, &plan));
        assert!(!MountedScrollSource::new(4, owner, &state).matches_relocated(&original, &plan));
        assert!(!MountedScrollSource::new(5, owner, &other).matches_relocated(&original, &plan));
        assert!(!MountedScrollSource::new(5, EntityId::from(2), &state).matches_relocated(&original, &plan));
        let retired = super::super::RecordSplicePlan::new(6, 0, &[(4..5, 0..0)]).unwrap();
        assert!(!MountedScrollSource::new(4, owner, &state).matches_relocated(&original, &retired));
    }

    #[test]
    fn sparse_mounted_routes_match_full_scan_through_acknowledgement_and_overflow() {
        let mut states: Vec<_> = (0..32).map(|_| Some(StateVersion::placement())).collect();
        let owner = EntityId::from(1);
        let mut sources: Vec<_> = states.iter().enumerate().map(|(index, state)| {
            MountedScrollSource::new(index, owner, state.as_ref().unwrap())
        }).collect();
        // One state can own multiple mounted listener routes.
        sources.push(MountedScrollSource::new(32, owner, states[7].as_ref().unwrap()));
        let mut routing = MountedScrollRouting::default();
        assert!(routing.changed_indices(&sources).is_empty());
        states[7].as_ref().unwrap().bump();
        states[7].as_ref().unwrap().bump();
        states[12].as_ref().unwrap().bump();
        assert_eq!(routing.changed_indices(&sources).as_slice(), &[7, 12, 32]);
        assert_eq!(routing.changed_indices(&sources).as_slice(), &[7, 12, 32]);
        for index in [7, 12, 32] {
            let state = states[if index == 32 { 7 } else { index }].as_ref().unwrap();
            sources[index].acknowledge(state);
        }
        routing.acknowledge_all();
        assert!(routing.changed_indices(&sources).is_empty());
        drop(states[3].take());
        assert_eq!(routing.changed_indices(&sources).as_slice(), &[3]);
        for _ in 0..300 {
            states[15].as_ref().unwrap().bump();
        }
        let expected: Vec<_> = sources.iter().enumerate()
            .filter_map(|(index, source)| (!source.unchanged()).then_some(index)).collect();
        assert_eq!(routing.changed_indices(&sources).as_slice(), expected.as_slice());
        routing.reset_frame(sources.len());
        assert_eq!(routing.changed_indices(&sources).as_slice(), expected.as_slice());
    }

    #[test]
    fn mounted_mutation_index_is_adopted_only_for_matching_source_ordinals() {
        let states: Vec<_> = (0..32).map(|_| StateVersion::placement()).collect();
        let owner = EntityId::from(1);
        let mut sources: Vec<_> = states.iter().enumerate()
            .map(|(index, state)| MountedScrollSource::new(index, owner, state)).collect();
        sources.push(MountedScrollSource::new(32, EntityId::from(2), &states[7]));
        let mut routing = MountedScrollRouting::default();
        assert!(routing.changed_indices(&sources).is_empty());
        let index = routing.index.clone();
        let capacity = routing.index.hash_capacity();

        routing.commit_frame(sources.len(), false);
        assert_eq!(routing.index, index);
        assert!(routing.cursor.is_none());
        states[7].bump();
        states[2].bump();
        assert_eq!(routing.changed_indices(&sources).as_slice(), &[2, 7, 32]);
        assert_eq!(routing.index.hash_capacity(), capacity);
        assert_eq!(routing.index, index);

        // Same count, different identity-to-ordinal mapping. The
        // partially collected dirty set must be discarded on rejection.
        sources.swap(2, 25);
        routing.commit_frame(sources.len(), true);
        assert_eq!(routing.changed_indices(&sources).as_slice(), &[7, 25, 32]);
        assert_ne!(routing.index, index);
        states[25].bump();
        assert_eq!(routing.changed_indices(&sources).as_slice(), &[2, 7, 25, 32]);
        assert!(routing.exact_bindings());

        sources.pop();
        routing.commit_frame(sources.len(), false);
        assert!(routing.index.is_empty());
        assert_eq!(routing.changed_indices(&sources).as_slice(), &[2, 7, 25]);

        sources.truncate(4);
        routing.commit_frame(sources.len(), false);
        assert!(routing.index.is_empty());
        assert_eq!(routing.index.hash_capacity(), 0);
        assert_eq!(routing.index.shared.capacity(), 0);
        assert_eq!(routing.changed_indices(&sources).as_slice(), &[2]);
    }

    #[test]
    fn stable_registration_borrows_committed_routes_until_publication() {
        let states: Vec<_> = (0..32).map(|_| StateVersion::placement()).collect();
        let owner = EntityId::from(1);
        let old: Vec<_> = states.iter().enumerate()
            .map(|(index, state)| MountedScrollSource::new(index, owner, state))
            .chain(std::iter::once(MountedScrollSource::new(32, EntityId::from(2), &states[7])))
            .collect();
        let mut routing = MountedScrollRouting::default();
        assert!(routing.changed_indices(&old).is_empty());
        let original = routing.index.clone();
        let capacity = routing.index.hash_capacity();
        let identity = old[7].read.id();
        let physical_slot = routing.index.slot(identity).unwrap() as *const usize;
        let mut candidate = Vec::new();
        let mut registration = MountedScrollRegistration::default();
        for (index, source) in old.iter().enumerate() {
            let previous = routing.reusable_routes(MountedSourceView::Compact(&old));
            // A capture may precede its listener, including a duplicate
            // state whose later occurrence already exists in the old index.
            registration.claim_with_previous(&mut candidate, source.owner, Some(&source.read),
                MountedScrollBinding::Row(index as u64), previous);
            candidate.push(source.clone());
            registration.appended_with_previous(&mut candidate, index, previous);
        }
        assert!(registration.borrowing);
        assert!(registration.routes.is_empty());
        assert_eq!(registration.observed, old.len());
        assert!(candidate.iter().enumerate().all(|(index, source)|
            source.binding() == Some(MountedScrollBinding::Row(index as u64))));
        routing.commit_registration(candidate.len(), &mut registration);
        assert!(routing.exact_bindings());
        assert!(routing.index_authenticated);
        assert_eq!(routing.index, original);
        assert_eq!(routing.index.hash_capacity(), capacity);
        assert_eq!(routing.index.slot(identity).unwrap() as *const usize, physical_slot);
        states[7].bump();
        assert_eq!(routing.changed_indices(&candidate).as_slice(), &[7, 32]);

        // Abandoning a speculative frame must not touch the committed
        // route directory or mutation cursor.
        let mut abandoned = candidate.clone();
        let previous = routing.reusable_routes(MountedSourceView::Compact(&candidate));
        registration.appended_with_previous(&mut abandoned, 0, previous);
        let read = abandoned[0].read.clone();
        registration.claim_with_previous(&mut abandoned, owner, Some(&read),
            MountedScrollBinding::View(1), previous);
        drop(registration);
        states[10].bump();
        assert_eq!(routing.changed_indices(&candidate).as_slice(), &[7, 10, 32]);
    }

    // Exercise real StateRead snapshots, not a second model of the journal.
    fn register_cursor_candidate(
        routing: &MountedScrollRouting,
        old: &[MountedScrollSource],
        next: &mut [MountedScrollSource],
    ) -> MountedScrollRegistration {
        let mut registration = MountedScrollRegistration::default();
        let previous = routing.reusable_routes(MountedSourceView::Compact(old));
        registration.appended_with_previous(next, 0, previous);
        if let Some(source) = next.first() {
            let owner = source.owner;
            let read = source.read.clone();
            registration.claim_with_previous(
                next, owner, Some(&read), MountedScrollBinding::Row(0), previous,
            );
        }
        registration
    }

    fn storage_dirty(routing: &mut MountedScrollRouting, storage: &MountedSourceStorage) -> Vec<usize> {
        let mut dirty = Vec::new();
        routing.visit_changed(storage.view(), |rank, _, _| dirty.push(rank));
        dirty.sort_unstable();
        dirty
    }

    fn storage_registration(routing: &MountedScrollRouting, old: &MountedSourceStorage,
        next: &mut MountedSourceStorage) -> MountedScrollRegistration
    {
        let previous = routing.reusable_routes(old.view());
        let sources = next.compact_mut();
        let mut registration = MountedScrollRegistration::default();
        registration.appended_with_previous(sources, 0, previous);
        if let Some(source) = sources.first() {
            let owner = source.owner;
            let read = source.read.clone();
            registration.claim_with_previous(sources, owner, Some(&read), MountedScrollBinding::Row(0), previous);
        }
        registration
    }

    fn bound_replay_fixture(states: &[StateVersion], claims: &[usize], paged: bool)
        -> (MountedSourceStorage, MountedScrollRouting)
    {
        let owner = EntityId::from(1);
        let mut old = MountedSourceStorage::Compact(states.iter().enumerate().map(|(rank, state)|
            MountedScrollSource::new(rank, owner, state)).collect());
        let mut registration = MountedScrollRegistration::default();
        for &rank in claims {
            registration.claim_with_previous(old.compact_mut(), owner, Some(&StateRead::new(&states[rank])),
                MountedScrollBinding::Row(rank as u64), None);
        }
        let mut routing = MountedScrollRouting::default();
        routing.commit_source_storage(&mut old, &mut registration, &mut MountedSourceStorage::default());
        assert!(routing.exact_bindings && routing.bound_count == claims.len());
        if paged {
            old.promote();
            routing.index.clear();
            routing.index_authenticated = false;
            routing.cursor = None;
        }
        assert!(storage_dirty(&mut routing, &old).is_empty());
        (old, routing)
    }

    fn defer_bound_claim(registration: &mut MountedScrollRegistration, old: &MountedSourceStorage,
        routing: &MountedScrollRouting, rank: usize, binding: MountedScrollBinding,
    ) -> bool {
        let source = &old[rank];
        registration.defer_capture_claim(old.view(), &routing.index, source.owner, Some(&source.read), binding)
    }

    // CPU-only transaction fixture. This exercises the actual Rust
    // registration and publication methods, not a model or GPU timing.
    // Keep the same fixture, states, claims and publication workload
    // across direct adoption and the ordinary concrete candidate path.
    fn mounted_replay_sample(
        old: &mut MountedSourceStorage, next: &mut MountedSourceStorage,
        routing: &mut MountedScrollRouting, states: &[StateVersion],
        claims: &[usize], deferred: bool,
    ) {
        let mut registration = MountedScrollRegistration::default();
        let previous = routing.reusable_routes(old.view()).expect("authenticated route fixture");
        if deferred {
            assert!(registration.defer_replay_range(&(0..old.len()), 0, old.view().paged()));
        } else {
            next.compact_mut().extend(old.iter().cloned());
            registration.appended_with_previous(next.compact_mut(), 0, Some(previous));
        }
        for &rank in claims {
            let read = StateRead::new(&states[rank]);
            let binding = MountedScrollBinding::Row(rank as u64);
            if deferred {
                assert!(registration.defer_capture_claim(old.view(), &routing.index,
                    EntityId::from(1), Some(&read), binding));
            } else {
                registration.claim_with_previous(next.compact_mut(), EntityId::from(1),
                    Some(&read), binding, Some(previous));
            }
        }
        routing.commit_source_storage(next, &mut registration, old);
        std::mem::swap(old, next);
        next.clear();
    }

    fn check_mounted_replay_fixture(
        old: &MountedSourceStorage, routing: &mut MountedScrollRouting,
        states: &[StateVersion], claims: &[usize], paged: bool,
    ) {
        assert_eq!(old.len(), states.len());
        assert_eq!(old.view().paged(), paged);
        assert!(routing.exact_bindings && routing.bound_count == claims.len());
        assert!(storage_dirty(routing, old).is_empty());
        assert!(routing.index_authenticated);
        for (rank, source) in old.iter().enumerate() {
            assert_eq!(source.read.id(), StateRead::new(&states[rank]).id());
            assert_eq!(source.binding(), claims.binary_search(&rank).ok()
                .map(|_| MountedScrollBinding::Row(rank as u64)));
            assert_eq!(routing.index.get(source.read.id()), &[old.view().route_key(rank).unwrap()]);
        }
    }

    // Change a late binding while keeping the source identities fixed.
    // Sparse coverage moves one claim to an unbound rank; dense coverage
    // retires one claim. Alternation restores the original set on the
    // following sample, so both paths see identical recurring churn.
    fn mounted_replay_alternate_claims(claims: &[usize], count: usize) -> Vec<usize> {
        let mut alternate = claims.to_vec();
        let last = alternate.last_mut().expect("nonempty claim fixture");
        if *last == count - 1 {
            alternate.pop();
        } else {
            *last = count - 1;
        }
        assert!(!alternate.is_empty());
        alternate
    }

    #[test]
    fn mounted_replay_scaling_smoke() {
        for (count, paged) in [(16, false), (256, false), (256, true)] {
            if paged && usize::BITS < 64 { continue; }
            let states: Vec<_> = (0..count).map(|_| StateVersion::placement()).collect();
            for stride in [1, 16] {
                let claims: Vec<_> = (0..count).step_by(stride).collect();
                let alternate = mounted_replay_alternate_claims(&claims, count);
                for deferred in [false, true] {
                    let (mut old, mut routing) = bound_replay_fixture(&states, &claims, paged);
                    let mut next = MountedSourceStorage::default();
                    for active_claims in [&claims, &claims, &alternate, &claims, &alternate, &claims] {
                        mounted_replay_sample(&mut old, &mut next, &mut routing, &states, active_claims, deferred);
                        check_mounted_replay_fixture(&old, &mut routing, &states, active_claims, paged);
                    }
                }
            }
        }
    }

    /// Run in release mode, on an otherwise idle machine, with a single
    /// test thread. Latency and DHAT allocation measurements are separate.
    /// This is a current-revision path comparison, not a historical A/B.
    /// Deferred admission may fall back to concrete publication when a
    /// missing sparse binding lies outside the bounded discovery budget.
    #[test]
    #[ignore = "explicit native mounted-source CPU and allocation measurement"]
    fn mounted_replay_scaling_native() {
        let samples = std::env::var("GPUI_MOUNTED_REPLAY_SAMPLES").ok()
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(if cfg!(feature = "dhat-heap") { 16 } else { 256 });
        let minimum = if cfg!(feature = "dhat-heap") { 1 } else { 100 };
        assert!((minimum..=10_000).contains(&samples));
        for (count, paged) in [(16, false), (256, false), (256, true), (4096, true)] {
            if paged && usize::BITS < 64 { continue; }
            for (stride, churn) in [(1, false), (16, false), (1, true), (16, true)] {
                let states: Vec<_> = (0..count).map(|_| StateVersion::placement()).collect();
                let claims: Vec<_> = (0..count).step_by(stride).collect();
                let alternate = mounted_replay_alternate_claims(&claims, count);
                let (mut direct, mut direct_routing) = bound_replay_fixture(&states, &claims, paged);
                let (mut concrete, mut concrete_routing) = bound_replay_fixture(&states, &claims, paged);
                let mut direct_scratch = MountedSourceStorage::default();
                let mut concrete_scratch = MountedSourceStorage::default();
                let mut adopted = 0usize;
                let mut fallback = 0usize;
                #[allow(unused_mut)] // Mutated only by the latency build.
                let mut timings: [Vec<u64>; 2] = std::array::from_fn(|_| Vec::with_capacity(samples));
                #[allow(unused_mut)] // Mutated only by the allocation build.
                let mut blocks: [Vec<u64>; 2] = std::array::from_fn(|_| Vec::with_capacity(samples));
                #[allow(unused_mut)] // Mutated only by the allocation build.
                let mut bytes: [Vec<u64>; 2] = std::array::from_fn(|_| Vec::with_capacity(samples));
                #[allow(unused_mut)] // Mutated only by the allocation build.
                let mut peaks: [Vec<usize>; 2] = std::array::from_fn(|_| Vec::with_capacity(samples));
                #[allow(unused_mut)] // Mutated only by the allocation build.
                let mut live: [Vec<usize>; 2] = std::array::from_fn(|_| Vec::with_capacity(samples));
                for iteration in 0..samples + 16 {
                    let active_claims = if churn && iteration % 2 == 0 { &alternate } else { &claims };
                    // Balance which path runs first within each churn phase,
                    // not just across the combined sample stream.
                    let first = if churn { (iteration / 2) % 2 } else { iteration % 2 };
                    for offset in 0..2 {
                        let index = (first + offset) % 2;
                        let (old, scratch, routing) = if index == 0 {
                            (&mut direct, &mut direct_scratch, &mut direct_routing)
                        } else {
                            (&mut concrete, &mut concrete_scratch, &mut concrete_routing)
                        };
                        if iteration < 16 {
                            mounted_replay_sample(old, scratch, routing, &states, active_claims, index == 0);
                        } else {
                            #[cfg(not(feature = "dhat-heap"))]
                            {
                                let start = std::time::Instant::now();
                                mounted_replay_sample(old, scratch, routing, &states, active_claims, index == 0);
                                timings[index].push(start.elapsed().as_nanos() as u64);
                            }
                            #[cfg(feature = "dhat-heap")]
                            {
                                let profiler = dhat::Profiler::builder().testing().build();
                                mounted_replay_sample(old, scratch, routing, &states, active_claims, index == 0);
                                let stats = dhat::HeapStats::get();
                                drop(profiler);
                                blocks[index].push(stats.total_blocks);
                                bytes[index].push(stats.total_bytes);
                                peaks[index].push(stats.max_bytes);
                                live[index].push(stats.curr_bytes);
                            }
                        }
                        // Observe the decision after timing/profiling. The
                        // concrete path never requests deferred admission.
                        if iteration >= 16 && index == 0 {
                            if routing.last_replay_adopted { adopted += 1; }
                            else { fallback += 1; }
                        }
                        if index == 1 { assert!(!routing.last_replay_adopted); }
                        // Checks and route polling are outside the sample.
                        check_mounted_replay_fixture(old, routing, &states, active_claims, paged);
                    }
                }
                assert_eq!(adopted + fallback, samples);
                for (index, (old, scratch)) in [(&direct, &direct_scratch), (&concrete, &concrete_scratch)].into_iter().enumerate() {
                    let mut ordered = timings[index].clone();
                    ordered.sort_unstable();
                    let percentile = |p: usize| (!ordered.is_empty())
                        .then(|| ordered[(ordered.len() * p).div_ceil(100) - 1]);
                    println!("GPUI_MOUNTED_REPLAY {}", serde_json::json!({
                        "sources": count, "claims": claims.len(), "paged": paged,
                        "workload": if churn { "binding_churn" } else { "stable" },
                        "alternate_claims": if churn { alternate.len() } else { claims.len() },
                        "path": if index == 0 { "deferred" } else { "concrete" },
                        "samples": samples,
                        "deferred_adopted": if index == 0 { adopted } else { 0 },
                        "deferred_fallback": if index == 0 { fallback } else { 0 },
                        "mode": if cfg!(feature = "dhat-heap") { "allocation" } else { "latency" },
                        "p50_ns": percentile(50), "p95_ns": percentile(95), "p99_ns": percentile(99),
                        "max_ns": ordered.last(), "draw_ns": timings[index],
                        "allocation_blocks": blocks[index], "allocation_bytes": bytes[index],
                        "scoped_peak_bytes": peaks[index], "scoped_live_bytes": live[index],
                        "source_backing_inline_bytes": old.retained_inline_bytes()
                            .saturating_add(scratch.retained_inline_bytes()),
                    }));
                }
            }
        }
    }

    #[test]
    fn mounted_bound_replay_adopts_complete_store_and_sparse_binding_changes() {
        let states: Vec<_> = (0..256).map(|_| StateVersion::placement()).collect();
        let (mut old, mut routing) = bound_replay_fixture(&states, &[3, 80, 200], false);
        states[80].bump();
        assert_eq!(storage_dirty(&mut routing, &old), vec![80]);
        let cursor = routing.cursor;
        let pointer = &old[100] as *const _;
        let mut registration = MountedScrollRegistration::default();
        let mut next = MountedSourceStorage::default();
        assert!(defer_bound_claim(&mut registration, &old, &routing, 200, MountedScrollBinding::Row(200)));
        assert!(registration.defer_replay_prefix(&(0..128), true, false));
        assert!(defer_bound_claim(&mut registration, &old, &routing, 80, MountedScrollBinding::View(9)));
        assert!(defer_bound_claim(&mut registration, &old, &routing, 3, MountedScrollBinding::Row(3)));
        assert!(defer_bound_claim(&mut registration, &old, &routing, 41, MountedScrollBinding::Row(41)));
        assert!(registration.defer_replay_prefix(&(128..256), true, false));
        assert!(next.is_empty());
        routing.commit_source_storage(&mut next, &mut registration, &mut old);
        assert!(old.is_empty());
        assert_eq!(&next[100] as *const _, pointer);
        assert!(routing.cursor == cursor && routing.exact_bindings && routing.bound_count == 4);
        assert_eq!(next[80].binding(), Some(MountedScrollBinding::View(9)));
        assert_eq!(next[41].binding(), Some(MountedScrollBinding::Row(41)));
        assert_eq!(next[40].binding(), None);
        assert_eq!(storage_dirty(&mut routing, &next), vec![80]);
    }

    #[test]
    fn mounted_bound_replay_retires_capture_in_native_gap() {
        if usize::BITS < 64 { return; }
        let states: Vec<_> = (0..256).map(|_| StateVersion::placement()).collect();
        let (mut old, mut routing) = bound_replay_fixture(&states, &[5, 35, 210], true);
        let stable = old.view().route_key(210).unwrap();
        let pointer = &old[210] as *const _;
        states[35].bump();
        states[210].bump();
        assert_eq!(storage_dirty(&mut routing, &old), vec![35, 210]);
        let mut registration = MountedScrollRegistration::default();
        let mut next = MountedSourceStorage::default();
        assert!(registration.defer_replay_prefix(&(0..35), true, true));
        assert!(registration.defer_replay_prefix(&(36..256), true, true));
        assert!(defer_bound_claim(&mut registration, &old, &routing, 5, MountedScrollBinding::Row(5)));
        assert!(defer_bound_claim(&mut registration, &old, &routing, 210, MountedScrollBinding::View(7)));
        routing.commit_source_storage(&mut next, &mut registration, &mut old);
        assert!(old.is_empty() && next.view().paged());
        assert_eq!(next.len(), 255);
        assert_eq!(next.view().route_key(209), Some(stable));
        assert_eq!(&next[209] as *const _, pointer);
        assert_eq!(next[209].binding(), Some(MountedScrollBinding::View(7)));
        assert!(routing.exact_bindings && routing.bound_count == 2);
        assert!(routing.index.get(StateRead::new(&states[35]).id()).is_empty());
        assert_eq!(storage_dirty(&mut routing, &next), vec![209]);
    }

    #[test]
    fn stable_claim_words_merge_out_of_order_and_reject_duplicate_or_retired_bits() {
        let mut claims = StableClaims::default();
        for rank in [130, 0, 63, 64, 131, 5, 127, 65] { claims.push(rank); }
        assert_eq!(claims.certify(132, &[]), Some(8));
        assert_eq!(claims.words.len(), 3);
        assert_eq!(claims.unclaimed(60..68).collect::<Vec<_>>(), vec![60, 61, 62, 66, 67]);
        assert_eq!(claims.unclaimed(127..132).collect::<Vec<_>>(), vec![128, 129]);
        assert!(claims.contains(130) && !claims.contains(129));
        assert!(claims.certify(132, &[(63..64, 0..0)]).is_none());
        claims.push(64);
        assert!(claims.certify(132, &[]).is_none());
        // No duplicate was silently discarded by failed certification.
        assert_eq!(claims.words.iter().copied().flat_map(StableClaimWord::ranks)
            .filter(|rank| *rank == 64).count(), 2);
    }

    #[test]
    fn mounted_dense_stable_claims_clear_missing_bindings_with_native_cut_adoption() {
        if usize::BITS < 64 { return; }
        let states: Vec<_> = (0..256).map(|_| StateVersion::placement()).collect();
        let ranks: Vec<_> = (0..256).collect();
        let (mut old, mut routing) = bound_replay_fixture(&states, &ranks, true);
        let stable_key = old.view().route_key(200).unwrap();
        let stable_ptr = &old[200] as *const _;
        let cut_key = old.view().route_key(37).unwrap();
        let mut registration = MountedScrollRegistration::default();
        let mut next = MountedSourceStorage::default();
        assert!(registration.defer_replay_range(&(0..35), 0, true));
        assert!(registration.defer_replay_range(&(36..256), 0, true));
        for rank in (0..35).chain(36..256) {
            if rank == 37 || rank == 190 { continue; }
            let binding = if rank == 36 { MountedScrollBinding::View(36) }
                else { MountedScrollBinding::Row(rank as u64) };
            assert!(defer_bound_claim(&mut registration, &old, &routing, rank, binding));
        }
        assert_eq!(registration.stable_claims.words.len(), 4);
        assert_eq!(registration.replay_claims.len(), 1);
        assert!(next.is_empty());
        routing.commit_source_storage(&mut next, &mut registration, &mut old);
        assert!(routing.last_replay_adopted);
        assert!(old.is_empty() && next.view().paged());
        assert_eq!(next.len(), 255);
        assert_eq!(routing.bound_count, 253);
        assert!(routing.exact_bindings);
        assert_eq!(next[35].binding(), Some(MountedScrollBinding::View(36)));
        assert_eq!(next[36].binding(), None);
        assert_eq!(next[189].binding(), None);
        assert!(next.view().resolve_route(cut_key).is_none());
        assert_eq!(next.view().route_key(199), Some(stable_key));
        assert_eq!(&next[199] as *const _, stable_ptr);
        assert_eq!(next[199].binding(), Some(MountedScrollBinding::Row(200)));
    }

    #[test]
    fn mounted_sparse_missing_claim_budget_falls_back_without_mutating_old() {
        let states: Vec<_> = (0..128).map(|_| StateVersion::placement()).collect();
        let (mut old, mut routing) = bound_replay_fixture(&states, &[100], false);
        let mut registration = MountedScrollRegistration::default();
        let mut next = MountedSourceStorage::default();
        assert!(registration.defer_replay_range(&(0..128), 0, false));
        assert!(routing.adopt_replayed_sources(&mut old, next.compact_mut(), &mut registration).is_none());
        assert_eq!(old[100].binding(), Some(MountedScrollBinding::Row(100)));
        routing.commit_source_storage(&mut next, &mut registration, &mut old);
        assert!(!routing.last_replay_adopted);
        assert!(routing.exact_bindings && routing.bound_count == 0);
        assert!(next.iter().all(|source| source.binding().is_none()));
    }

    #[test]
    fn mounted_shared_state_claims_adopt_unique_owners_but_reject_duplicate_owner() {
        let states: Vec<_> = (0..64).map(|_| StateVersion::placement()).collect();
        for ambiguous in [false, true] {
            let owner = EntityId::from(1);
            let other = if ambiguous { owner } else { EntityId::from(2) };
            let mut old = MountedSourceStorage::Compact((0..64).map(|rank| {
                let (state, source_owner) = if rank == 20 { (&states[3], other) } else { (&states[rank], owner) };
                MountedScrollSource::new(rank, source_owner, state)
            }).collect());
            let mut routing = MountedScrollRouting::default();
            let mut registration = MountedScrollRegistration::default();
            routing.commit_source_storage(&mut old, &mut registration, &mut MountedSourceStorage::default());
            assert!(storage_dirty(&mut routing, &old).is_empty());
            assert!(registration.defer_replay_range(&(0..64), 0, false));
            let claim = registration.defer_capture_claim(old.view(), &routing.index, owner,
                Some(&StateRead::new(&states[3])), MountedScrollBinding::Row(3));
            assert_eq!(claim, !ambiguous);
            if !ambiguous {
                assert!(registration.defer_capture_claim(old.view(), &routing.index, other,
                    Some(&StateRead::new(&states[3])), MountedScrollBinding::View(20)));
                let mut next = MountedSourceStorage::default();
                routing.commit_source_storage(&mut next, &mut registration, &mut old);
                assert!(old.is_empty() && routing.exact_bindings && routing.bound_count == 2);
                assert_eq!(next[3].binding(), Some(MountedScrollBinding::Row(3)));
                assert_eq!(next[20].binding(), Some(MountedScrollBinding::View(20)));
            }
        }
    }

    #[test]
    fn mounted_bound_replay_missing_and_duplicate_claims_reauthenticate() {
        let states: Vec<_> = (0..64).map(|_| StateVersion::placement()).collect();
        for duplicate in [false, true] {
            let (mut old, mut routing) = bound_replay_fixture(&states, &[3, 20], false);
            let mut registration = MountedScrollRegistration::default();
            let mut next = MountedSourceStorage::default();
            assert!(registration.defer_replay_prefix(&(0..64), true, false));
            assert!(defer_bound_claim(&mut registration, &old, &routing, 3, MountedScrollBinding::Row(3)));
            if duplicate {
                assert!(defer_bound_claim(&mut registration, &old, &routing, 3, MountedScrollBinding::View(99)));
            }
            routing.commit_source_storage(&mut next, &mut registration, &mut old);
            assert_eq!(next.len(), 64);
            assert_eq!(next[20].binding(), None);
            if duplicate {
                assert!(!routing.exact_bindings);
                assert_eq!(next[3].binding(), None);
            } else {
                assert!(routing.exact_bindings && routing.bound_count == 1);
                assert_eq!(next[3].binding(), Some(MountedScrollBinding::Row(3)));
            }
        }
    }

    #[test]
    fn mounted_mixed_native_replay_appends_only_disjoint_unbound_sources() {
        if usize::BITS < 64 { return; }
        let states: Vec<_> = (0..260).map(|_| StateVersion::placement()).collect();
        let (mut old, mut routing) = bound_replay_fixture(&states[..256], &[3, 200], true);
        let stable = old.view().route_key(200).unwrap();
        let pointer = &old[200] as *const _;
        let mut registration = MountedScrollRegistration::default();
        let mut next = MountedSourceStorage::default();
        assert!(registration.defer_replay_prefix(&(0..256), true, true));
        for rank in [3, 200] {
            assert!(defer_bound_claim(&mut registration, &old, &routing, rank, MountedScrollBinding::Row(rank as u64)));
        }
        for rank in 256..260 {
            assert!(registration.can_defer_entering(old.view(), next.len()));
            registration.replay_entering += 1;
            next.push(MountedScrollSource::new(rank, EntityId::from(1), &states[rank]));
        }
        states[258].bump();
        routing.commit_source_storage(&mut next, &mut registration, &mut old);
        assert!(old.is_empty() && next.view().paged());
        assert_eq!(next.len(), 260);
        assert_eq!(next.view().route_key(200), Some(stable));
        assert_eq!(&next[200] as *const _, pointer);
        assert!(routing.exact_bindings && routing.bound_count == 2);
        assert_eq!(storage_dirty(&mut routing, &next), vec![258]);
        assert_eq!(routing.index.get(StateRead::new(&states[258]).id()), &[next.view().route_key(258).unwrap()]);
    }

    #[test]
    fn mounted_mixed_replay_adopts_multiple_insertions_retirements_and_entering_claims() {
        if usize::BITS < 64 { return; }
        let states: Vec<_> = (0..260).map(|_| StateVersion::placement()).collect();
        let owner = EntityId::from(1);
        let (mut old, mut routing) = bound_replay_fixture(&states[..256], &[3, 35, 200], true);
        let stable_id = old.view().route_key(200).unwrap();
        let stable_ptr = &old[200] as *const _;
        let retired_id = old.view().route_key(35).unwrap();
        let mut next = MountedSourceStorage::default();
        let mut registration = MountedScrollRegistration::default();

        // Claim before entering listener, then insert before the first
        // retained range. Only the newly registered record is concrete.
        assert!(registration.defer_entering_claim(old.view(), &routing.index, next.len(),
            owner, Some(&StateRead::new(&states[256])), MountedScrollBinding::Row(256)));
        let push = |registration: &mut MountedScrollRegistration, next: &mut MountedSourceStorage, rank| {
            assert!(registration.can_defer_entering(old.view(), next.len()));
            registration.replay_entering += 1;
            next.push(MountedScrollSource::new(rank, owner, &states[rank]));
        };
        push(&mut registration, &mut next, 256);
        assert!(registration.defer_replay_range(&(0..35), next.len(), true));
        assert!(defer_bound_claim(&mut registration, &old, &routing, 3, MountedScrollBinding::Row(3)));
        push(&mut registration, &mut next, 257);
        push(&mut registration, &mut next, 258);
        assert!(registration.defer_entering_claim(old.view(), &routing.index, next.len(),
            owner, Some(&StateRead::new(&states[258])), MountedScrollBinding::View(258)));
        assert!(registration.defer_replay_range(&(37..180), next.len(), true));
        assert!(registration.defer_replay_range(&(180..256), next.len(), true));
        assert!(defer_bound_claim(&mut registration, &old, &routing, 200, MountedScrollBinding::View(200)));
        push(&mut registration, &mut next, 259);
        assert_eq!(next.len(), 4);
        assert_eq!(registration.replay_edits.as_slice(), &[(0..0, 0..1), (35..37, 1..3)]);

        states[35].bump();
        states[200].bump();
        assert_eq!(storage_dirty(&mut routing, &old), vec![35, 200]);
        states[258].bump();
        routing.commit_source_storage(&mut next, &mut registration, &mut old);
        assert!(old.is_empty() && next.view().paged());
        assert_eq!(next.len(), 258);
        assert_eq!(next.view().route_key(201), Some(stable_id));
        assert_eq!(&next[201] as *const _, stable_ptr);
        assert!(next.view().resolve_route(retired_id).is_none());
        assert!(routing.exact_bindings && routing.bound_count == 4);
        assert_eq!(next[0].binding(), Some(MountedScrollBinding::Row(256)));
        assert_eq!(next[37].binding(), Some(MountedScrollBinding::View(258)));
        assert_eq!(next[201].binding(), Some(MountedScrollBinding::View(200)));
        assert_eq!(storage_dirty(&mut routing, &next), vec![37, 201]);
        let expected = std::iter::once(256).chain(0..35).chain([257, 258])
            .chain(37..256).chain(std::iter::once(259));
        for (rank, id) in expected.enumerate() {
            assert_eq!(next[rank].read.id(), StateRead::new(&states[id]).id());
            let key = next.view().route_key(rank).unwrap();
            assert!(routing.index.get(next[rank].read.id()).contains(&key));
            assert_eq!(next.view().resolve_route(key).map(|(rank, _)| rank), Some(rank));
        }
    }

    #[test]
    fn mounted_mixed_replay_fallback_preserves_interleaved_order_and_reauthenticates() {
        let states: Vec<_> = (0..68).map(|_| StateVersion::placement()).collect();
        let owner = EntityId::from(1);
        let (old, routing) = bound_replay_fixture(&states[..64], &[4, 30], false);
        let mut next = MountedSourceStorage::default();
        let mut registration = MountedScrollRegistration::default();
        // Use the same edit stream as a paged candidate, then force the
        // ordinary path. No old binding may survive without a claim.
        assert!(registration.defer_replay_range(&(0..10), 0, true));
        registration.replay_entering += 1;
        next.push(MountedScrollSource::new(64, owner, &states[64]));
        assert!(registration.defer_replay_range(&(12..40), next.len(), true));
        registration.replay_entering += 1;
        next.push(MountedScrollSource::new(65, owner, &states[65]));
        assert!(defer_bound_claim(&mut registration, &old, &routing, 30, MountedScrollBinding::View(30)));
        registration.entering_claims.push((owner, StateRead::new(&states[65]), MountedScrollBinding::Row(65)));
        assert!(registration.defer_replay_range(&(40..64), next.len(), true));
        registration.materialize_replay_prefix(old.view(), next.compact_mut(), routing.reusable_routes(old.view()));
        assert!(!registration.has_deferred_sources());
        assert_eq!(next.len(), 64);
        let expected = (0..10).chain(std::iter::once(64)).chain(12..40)
            .chain(std::iter::once(65)).chain(40..64);
        for (rank, id) in expected.enumerate() {
            assert_eq!(next[rank].read.id(), StateRead::new(&states[id]).id());
        }
        assert_eq!(next[4].binding(), None);
        assert_eq!(next[29].binding(), Some(MountedScrollBinding::View(30)));
        assert_eq!(next[39].binding(), Some(MountedScrollBinding::Row(65)));
        assert!(registration.finish().0);
        assert_eq!(old[4].binding(), Some(MountedScrollBinding::Row(4)));
    }

    #[test]
    fn mounted_mixed_entering_claim_rejects_shared_and_stale_snapshots() {
        if usize::BITS < 64 { return; }
        let states: Vec<_> = (0..130).map(|_| StateVersion::placement()).collect();
        let owner = EntityId::from(1);
        for duplicate in [false, true] {
            let (mut old, mut routing) = bound_replay_fixture(&states[..128], &[], true);
            let pointer = &old[100] as *const _;
            let mut next = MountedSourceStorage::default();
            let mut registration = MountedScrollRegistration::default();
            assert!(registration.defer_replay_range(&(0..64), 0, true));
            assert!(registration.defer_entering_claim(old.view(), &routing.index, next.len(),
                owner, Some(&StateRead::new(&states[128])), MountedScrollBinding::Row(128)));
            if !duplicate { states[128].bump(); }
            registration.replay_entering += 1;
            next.push(MountedScrollSource::new(128, owner, &states[128]));
            if duplicate {
                registration.replay_entering += 1;
                next.push(MountedScrollSource::new(129, owner, &states[128]));
            }
            assert!(registration.defer_replay_range(&(64..128), next.len(), true));
            assert!(routing.adopt_replayed_sources(&mut old, next.compact_mut(), &mut registration).is_none());
            assert_eq!(&old[100] as *const _, pointer);
            assert_eq!(old.len(), 128);
            registration.materialize_replay_prefix(old.view(), next.compact_mut(), routing.reusable_routes(old.view()));
            assert!(!registration.finish().0);
            assert_eq!(next[64].binding(), None);
        }
    }

    #[test]
    fn mounted_deferred_bound_claim_before_listener_flushes_into_pending_registration() {
        let states: Vec<_> = (0..64).map(|_| StateVersion::placement()).collect();
        let (old, routing) = bound_replay_fixture(&states, &[20], false);
        let mut registration = MountedScrollRegistration::default();
        let mut next = MountedSourceStorage::default();
        assert!(defer_bound_claim(&mut registration, &old, &routing, 20, MountedScrollBinding::Row(20)));
        assert!(registration.defer_replay_prefix(&(0..10), true, false));
        let previous = routing.reusable_routes(old.view());
        registration.materialize_replay_prefix(old.view(), next.compact_mut(), previous);
        assert_eq!(registration.pending, 1);
        let start = next.len();
        next.compact_mut().extend(old.view().range(10..64).cloned());
        registration.appended_with_previous(next.compact_mut(), start, previous);
        assert_eq!(registration.pending, 0);
        assert_eq!(next[20].binding(), Some(MountedScrollBinding::Row(20)));
        assert!(registration.finish().0);
    }

    #[test]
    fn mounted_unbound_complete_replay_adopts_store_without_materializing() {
        use crate::{MouseDownEvent, window::hitbox::MouseListener};
        let states: Vec<_> = (0..256).map(|_| StateVersion::placement()).collect();
        let owner = EntityId::from(1);
        let mut old_mouse = MouseListenerStore::default();
        let mut old = MountedSourceStorage::default();
        for state in &states {
            old.push(MountedScrollSource::new_native(old_mouse.next_occurrence(), owner, state));
            old_mouse.push(MouseListener::new::<MouseDownEvent>(Box::new(|_, _, _, _| {})));
        }
        old_mouse.freeze();
        let mut routing = MountedScrollRouting::default();
        let mut empty = MountedSourceStorage::default();
        let mut registration = MountedScrollRegistration::default();
        routing.commit_source_storage(&mut old, &mut registration, &mut empty);
        assert!(routing.unclaimed);
        assert!(storage_dirty(&mut routing, &old).is_empty());
        states[17].bump();
        assert_eq!(storage_dirty(&mut routing, &old), vec![17]);
        let cursor = routing.cursor;
        let pointer = &old[200] as *const _;
        let mut next = MountedSourceStorage::default();
        let mut next_mouse = MouseListenerStore::default();
        for listeners in [0..37, 37..128, 128..256] {
            let range = mounted_source_range(old.view(), &old_mouse, listeners.clone()).unwrap();
            assert_eq!(next_mouse.share_replay(&old_mouse, listeners), ReplayMouseIdentity::Retained);
            assert!(registration.defer_replay_prefix(&range, next.is_empty(), false));
        }
        assert!(next.is_empty() && registration.has_deferred_sources());
        routing.commit_source_storage(&mut next, &mut registration, &mut old);
        assert!(old.is_empty() && !registration.has_deferred_sources());
        assert_eq!(&next[200] as *const _, pointer);
        assert!(routing.cursor == cursor);
        assert!(routing.index_authenticated && routing.exact_bindings());
        assert_eq!(storage_dirty(&mut routing, &next), vec![17]);
        for (rank, source) in next.iter().enumerate() {
            assert_eq!(source.listener_position(&next_mouse), Some(rank));
            assert_eq!(source.binding(), None);
        }
    }

    #[test]
    fn mounted_unbound_replay_retires_native_gaps_without_source_materialization() {
        if usize::BITS < 64 { return; }
        let states: Vec<_> = (0..512).map(|_| StateVersion::placement()).collect();
        let owner = EntityId::from(1);
        let mut old = MountedSourceStorage::Compact(states.iter().enumerate()
            .map(|(rank, state)| MountedScrollSource::new(rank, owner, state)).collect());
        old.promote();
        let mut routing = MountedScrollRouting::default();
        routing.unclaimed = true;
        assert!(storage_dirty(&mut routing, &old).is_empty());
        let stable_key = old.view().route_key(400).unwrap();
        let stable_pointer = &old[400] as *const _;
        let cut_key = old.view().route_key(37).unwrap();
        let removed_key = old.view().route_key(35).unwrap();
        states[35].bump();
        states[400].bump();
        assert_eq!(storage_dirty(&mut routing, &old), vec![35, 400]);
        let cursor = routing.cursor;

        let mut next = MountedSourceStorage::default();
        let mut registration = MountedScrollRegistration::default();
        for range in [0..35, 37..180, 181..510] {
            assert!(registration.defer_replay_prefix(&range, next.is_empty(), true));
        }
        assert!(next.is_empty());
        routing.commit_source_storage(&mut next, &mut registration, &mut old);
        assert!(next.view().paged() && old.is_empty());
        assert_eq!(next.len(), 507);
        assert_eq!(next.view().route_key(397), Some(stable_key));
        assert_eq!(&next[397] as *const _, stable_pointer);
        assert!(next.view().resolve_route(cut_key).is_none());
        assert!(next.view().resolve_route(removed_key).is_none());
        assert!(routing.cursor == cursor);
        assert_eq!(storage_dirty(&mut routing, &next), vec![397]);
        let expected = (0..35).chain(37..180).chain(181..510).collect::<Vec<_>>();
        for (rank, state) in expected.into_iter().enumerate() {
            assert_eq!(next[rank].read.id(), StateRead::new(&states[state]).id());
            assert!(routing.index.get(next[rank].read.id()).contains(&next.view().route_key(rank).unwrap()));
        }
    }

    #[test]
    fn mounted_deferred_replay_flushes_only_carried_ranges_before_claim() {
        let states: Vec<_> = (0..64).map(|_| StateVersion::placement()).collect();
        let owner = EntityId::from(1);
        let old = MountedSourceStorage::Compact(states.iter().enumerate()
            .map(|(rank, state)| MountedScrollSource::new(rank, owner, state)).collect());
        let mut next = MountedSourceStorage::default();
        let mut registration = MountedScrollRegistration::default();
        assert!(registration.defer_replay_prefix(&(0..12), true, true));
        assert!(registration.defer_replay_prefix(&(14..35), true, true));
        assert!(!registration.defer_replay_prefix(&(10..15), true, true));
        registration.materialize_replay_prefix(old.view(), next.compact_mut(), None);
        assert_eq!(next.len(), 33);
        assert!(!registration.has_deferred_sources());
        let read = StateRead::new(&states[14]);
        registration.claim_with_previous(next.compact_mut(), owner, Some(&read), MountedScrollBinding::Row(7), None);
        assert_eq!(next[12].binding(), Some(MountedScrollBinding::Row(7)));
        assert!(registration.active && !registration.failed);
        assert!(!registration.defer_replay_prefix(&(35..40), false, true));
    }

    #[test]
    fn mounted_unbound_replay_tail_retirement_keeps_compact_allocation() {
        let states: Vec<_> = (0..64).map(|_| StateVersion::placement()).collect();
        let mut old = MountedSourceStorage::Compact(states.iter().enumerate().map(|(rank, state)|
            MountedScrollSource::new(rank, EntityId::from(1), state)).collect());
        let mut routing = MountedScrollRouting::default();
        routing.unclaimed = true;
        assert!(storage_dirty(&mut routing, &old).is_empty());
        let pointer = &old[10] as *const _;
        states[10].bump();
        states[63].bump();
        assert_eq!(storage_dirty(&mut routing, &old), vec![10, 63]);
        let mut next = MountedSourceStorage::default();
        let mut registration = MountedScrollRegistration::default();
        assert!(registration.defer_replay_prefix(&(0..60), next.is_empty(), false));
        routing.commit_source_storage(&mut next, &mut registration, &mut old);
        assert_eq!(next.len(), 60);
        assert!(!next.view().paged());
        assert_eq!(&next[10] as *const _, pointer);
        assert_eq!(storage_dirty(&mut routing, &next), vec![10]);
        assert!(routing.index.get(StateRead::new(&states[63]).id()).is_empty());
    }

    #[test]
    fn mounted_native_source_pages_adopt_middle_gaps_and_keep_stable_routes() {
        if usize::BITS < 64 { return; }
        let states: Vec<_> = (0..520).map(|_| StateVersion::placement()).collect();
        let owner = EntityId::from(1);
        let build = |ids: &[usize]| MountedSourceStorage::Compact(ids.iter().enumerate()
            .map(|(rank, &id)| MountedScrollSource::new(rank, owner, &states[id])).collect());
        let ids: Vec<_> = (0..512).collect();
        let mut old = build(&ids);
        let mut routing = MountedScrollRouting::default();
        assert!(storage_dirty(&mut routing, &old).is_empty());

        let mut first_ids = ids.clone();
        first_ids.insert(37, 512);
        let mut first = build(&first_ids);
        let mut registration = storage_registration(&routing, &old, &mut first);
        routing.commit_source_storage(&mut first, &mut registration, &mut old);
        assert!(first.view().paged());
        assert!(!old.view().paged());
        assert_eq!(routing.index.len, first.len());
        let stable_rank = 401;
        let stable_id = first.view().route_key(stable_rank).unwrap();
        let stable_ptr = &first[stable_rank] as *const MountedScrollSource;
        let stable_state = first[stable_rank].read.id();
        let cut_id = first.view().route_key(70).unwrap();

        // Insertion and deletion in separated pages. Neither the stable
        // suffix allocation nor its route key may be recreated.
        let mut second_ids = first_ids.clone();
        second_ids.insert(69, 513);
        second_ids.remove(181);
        let mut second = build(&second_ids);
        let mut registration = storage_registration(&routing, &first, &mut second);
        routing.commit_source_storage(&mut second, &mut registration, &mut first);
        assert!(second.view().paged());
        assert_eq!(second.view().route_key(stable_rank), Some(stable_id));
        assert_eq!(&second[stable_rank] as *const MountedScrollSource, stable_ptr);
        assert_eq!(routing.index.get(stable_state), &[stable_id]);
        assert!(second.view().resolve_route(cut_id).is_none());
        for (rank, &id) in second_ids.iter().enumerate() {
            assert_eq!(second[rank].read.id(), StateRead::new(&states[id]).id());
            let word = second.view().route_key(rank).unwrap();
            assert!(routing.index.get(second[rank].read.id()).contains(&word));
            assert_eq!(second.view().resolve_route(word).map(|(rank, _)| rank), Some(rank));
            assert_eq!(second[rank].listener, MountedListener::Fixture(rank));
        }
        states[400].bump();
        states[513].bump();
        assert_eq!(storage_dirty(&mut routing, &second), vec![69, stable_rank]);
        // A subsequent stable build keeps the same native identity.
        let mut third = build(&second_ids);
        let mut registration = storage_registration(&routing, &second, &mut third);
        routing.commit_source_storage(&mut third, &mut registration, &mut second);
        assert!(third.view().paged());
        assert_eq!(third.view().route_key(stable_rank), Some(stable_id));
        assert_eq!(&third[stable_rank] as *const MountedScrollSource, stable_ptr);
        assert!(storage_dirty(&mut routing, &third).is_empty());
    }

    #[test]
    fn mounted_native_routes_preserve_shared_snapshot_versions_and_compact_fallback() {
        if usize::BITS < 64 { return; }
        let states: Vec<_> = (0..260).map(|_| StateVersion::placement()).collect();
        let owner = EntityId::from(1);
        let mut old = MountedSourceStorage::Compact((0..256).map(|rank|
            MountedScrollSource::new(rank, owner, &states[rank])).collect());
        let mut routing = MountedScrollRouting::default();
        assert!(storage_dirty(&mut routing, &old).is_empty());
        let mut next = MountedSourceStorage::Compact(old.iter().cloned().collect());
        next.compact_mut().insert(33, MountedScrollSource::new(33, EntityId::from(2), &states[201]));
        let mut registration = storage_registration(&routing, &old, &mut next);
        routing.commit_source_storage(&mut next, &mut registration, &mut old);
        assert!(next.view().paged());
        assert_eq!(routing.index.get(StateRead::new(&states[201]).id()).len(), 2);
        states[201].bump();
        assert_eq!(storage_dirty(&mut routing, &next), vec![33, 202]);
        next[33].acknowledge(&states[201]);
        assert_eq!(storage_dirty(&mut routing, &next), vec![202]);

        // Dense reorder cannot adopt bounded gaps. Drop native routing,
        // then construct ordinal coverage for the actual compact frame.
        let mut dense = MountedSourceStorage::Compact(next.iter().rev().cloned().collect());
        let mut registration = storage_registration(&routing, &next, &mut dense);
        routing.commit_source_storage(&mut dense, &mut registration, &mut next);
        assert!(!dense.view().paged());
        assert_eq!(storage_dirty(&mut routing, &dense), vec![54]);
        assert_eq!(routing.index.get(StateRead::new(&states[201]).id()), &[54, 223]);
        next.clear();
        assert!(next.is_empty() && !next.view().paged());

        let mut small = MountedSourceStorage::Compact(dense.iter().take(2).cloned().collect());
        let mut registration = storage_registration(&routing, &dense, &mut small);
        routing.commit_source_storage(&mut small, &mut registration, &mut dense);
        assert!(!small.view().paged());
        assert!(routing.index.is_empty());
    }

    #[test]
    fn mounted_native_dense_shared_buckets_bound_build_projection() {
        if usize::BITS < 64 { return; }
        let states: Vec<_> = (0..260).map(|_| StateVersion::placement()).collect();
        let mut old = MountedSourceStorage::Compact((0..256).map(|rank| {
            let state = if (100..164).contains(&rank) { 100 } else { rank };
            MountedScrollSource::new(rank, EntityId::from(rank as u64 + 1), &states[state])
        }).collect());
        let mut routing = MountedScrollRouting::default();
        assert!(storage_dirty(&mut routing, &old).is_empty());
        let mut next = MountedSourceStorage::Compact(old.iter().cloned().collect());
        next.compact_mut().insert(35, MountedScrollSource::new(35, EntityId::from(999), &states[256]));
        let mut registration = storage_registration(&routing, &old, &mut next);
        routing.commit_source_storage(&mut next, &mut registration, &mut old);
        assert!(next.view().paged());
        let state_id = StateRead::new(&states[100]).id();
        assert_eq!(routing.index.get(state_id).len(), 64);
        states[100].bump();
        assert_eq!(storage_dirty(&mut routing, &next), (101..165).collect::<Vec<_>>());
        let stable_routes = routing.index.get(state_id).to_vec();

        // The shared bucket is too large for per-observation native
        // projection. Build registration materializes once, while
        // publication still adopts the same physical pages and routes.
        let mut stable = MountedSourceStorage::Compact(next.iter().cloned().collect());
        for rank in (101..165).step_by(2) { stable[rank].acknowledge(&states[100]); }
        let mut registration = storage_registration(&routing, &next, &mut stable);
        assert!(!registration.borrowing);
        routing.commit_source_storage(&mut stable, &mut registration, &mut next);
        assert!(stable.view().paged());
        assert_eq!(routing.index.get(state_id), stable_routes.as_slice());
        assert_eq!(storage_dirty(&mut routing, &stable), (102..165).step_by(2).collect::<Vec<_>>());
    }

    #[test]
    fn mounted_compact_tail_growth_does_not_promote_source_storage() {
        let states: Vec<_> = (0..130).map(|_| StateVersion::placement()).collect();
        let owner = EntityId::from(1);
        let mut old = MountedSourceStorage::Compact(states[..128].iter().enumerate()
            .map(|(rank, state)| MountedScrollSource::new(rank, owner, state)).collect());
        let mut routing = MountedScrollRouting::default();
        assert!(storage_dirty(&mut routing, &old).is_empty());
        let mut next = MountedSourceStorage::Compact(states.iter().enumerate()
            .map(|(rank, state)| MountedScrollSource::new(rank, owner, state)).collect());
        let mut registration = storage_registration(&routing, &old, &mut next);
        routing.commit_source_storage(&mut next, &mut registration, &mut old);
        assert!(!next.view().paged());
        assert!(routing.index_authenticated);
        assert_eq!(routing.index.get(StateRead::new(&states[129]).id()), &[129]);
    }

    #[test]
    fn mounted_cursor_adopts_pending_dirty_and_new_mutations() {
        let states: Vec<_> = (0..32).map(|_| StateVersion::placement()).collect();
        let owner = EntityId::from(1);
        let old: Vec<_> = states.iter().enumerate()
            .map(|(index, state)| MountedScrollSource::new(index, owner, state)).collect();
        let mut routing = MountedScrollRouting::default();
        assert!(routing.changed_indices(&old).is_empty());
        states[4].bump();
        states[6].bump();
        states[31].bump();
        assert_eq!(routing.changed_indices(&old).as_slice(), &[4, 6, 31]);
        let mut next = old[..30].to_vec();
        next[4].acknowledge(&states[4]);
        let mut registration = register_cursor_candidate(&routing, &old, &mut next);
        let cursor = routing.cursor;
        assert!(cursor.is_some());
        states[8].bump(); // Candidate construction precedes this mutation.
        routing.commit_registration_from(next.len(), &mut registration, &old);
        assert!(routing.cursor == cursor);
        assert_eq!(routing.changed_indices(&next).as_slice(), &[6, 8]);
        assert_eq!(routing.changed_indices(&next).as_slice(), &[6, 8]);
    }

    #[test]
    fn mounted_cursor_certifies_stale_replacement_and_older_same_state_read() {
        let states: Vec<_> = (0..33).map(|_| StateVersion::placement()).collect();
        let owner = EntityId::from(1);
        let stale = MountedScrollSource::new(5, owner, &states[5]);
        let replacement = MountedScrollSource::new(9, owner, &states[32]);
        states[5].bump();
        states[32].bump();
        let old: Vec<_> = states[..32].iter().enumerate()
            .map(|(index, state)| MountedScrollSource::new(index, owner, state)).collect();
        let mut routing = MountedScrollRouting::default();
        assert!(routing.changed_indices(&old).is_empty());
        let mut next = old.clone();
        next[5] = stale;
        next[9] = replacement;
        let mut registration = register_cursor_candidate(&routing, &old, &mut next);
        assert_eq!(registration.dirty_states.as_slice(), &[next[5].read.id(), next[9].read.id()]);
        let cursor = routing.cursor;
        routing.commit_registration_from(next.len(), &mut registration, &old);
        assert!(routing.cursor == cursor);
        assert_eq!(routing.changed_indices(&next).as_slice(), &[5, 9]);
        states[9].bump(); // Retired identity must not be routed.
        assert_eq!(routing.changed_indices(&next).as_slice(), &[5, 9]);
    }

    #[test]
    fn mounted_cursor_rejects_dense_stale_reads_and_advanced_observation() {
        let states: Vec<_> = (0..32).map(|_| StateVersion::placement()).collect();
        let owner = EntityId::from(1);
        let mut next: Vec<_> = states.iter().enumerate()
            .map(|(index, state)| MountedScrollSource::new(index, owner, state)).collect();
        for state in &states[..9] { state.bump(); }
        let old: Vec<_> = states.iter().enumerate()
            .map(|(index, state)| MountedScrollSource::new(index, owner, state)).collect();
        let mut routing = MountedScrollRouting::default();
        assert!(routing.changed_indices(&old).is_empty());
        let mut registration = register_cursor_candidate(&routing, &old, &mut next);
        assert!(registration.cursor.is_none());
        routing.commit_registration_from(next.len(), &mut registration, &old);
        assert!(routing.index_authenticated);
        assert!(routing.cursor.is_none());
        assert_eq!(routing.changed_indices(&next).as_slice(), &[0, 1, 2, 3, 4, 5, 6, 7, 8]);

        let mut candidate = next.clone();
        let mut registration = register_cursor_candidate(&routing, &next, &mut candidate);
        assert!(registration.cursor.is_some());
        states[12].bump();
        assert_eq!(routing.changed_indices(&next).as_slice(), &[0, 1, 2, 3, 4, 5, 6, 7, 8, 12]);
        routing.commit_registration_from(candidate.len(), &mut registration, &next);
        assert!(routing.cursor.is_none());
        assert_eq!(routing.changed_indices(&candidate).as_slice(), &[0, 1, 2, 3, 4, 5, 6, 7, 8, 12]);
    }

    #[test]
    fn mounted_cursor_preserves_dead_and_overflow_fallback() {
        let mut states: Vec<_> = (0..33).map(|_| Some(StateVersion::placement())).collect();
        let owner = EntityId::from(1);
        let old: Vec<_> = states[..32].iter().enumerate()
            .map(|(index, state)| MountedScrollSource::new(index, owner, state.as_ref().unwrap())).collect();
        let dead = MountedScrollSource::new(32, owner, states[32].as_ref().unwrap());
        drop(states[32].take());
        let mut routing = MountedScrollRouting::default();
        assert!(routing.changed_indices(&old).is_empty());
        let mut next = old.clone();
        next.push(dead);
        let mut registration = register_cursor_candidate(&routing, &old, &mut next);
        assert_eq!(registration.dirty_states.as_slice(), &[next[32].read.id()]);
        routing.commit_registration_from(next.len(), &mut registration, &old);
        assert!(routing.cursor.is_some());
        assert_eq!(routing.changed_indices(&next).as_slice(), &[32]);
        for _ in 0..300 { states[7].as_ref().unwrap().bump(); }
        assert_eq!(routing.changed_indices(&next).as_slice(), &[7, 32]);
    }

    #[test]
    fn dirty_state_bucket_retains_only_stale_occurrences_across_registration() {
        let state = StateVersion::placement();
        let old: Vec<_> = (0..64).map(|index|
            MountedScrollSource::new(index, EntityId::from(index as u64 + 1), &state)
        ).collect();
        let mut routing = MountedScrollRouting::default();
        assert!(routing.changed_indices(&old).is_empty());
        for _ in 0..12 { state.bump(); }
        assert_eq!(routing.changed_indices(&old).len(), 64);
        assert_eq!(routing.dirty_states.as_slice(), &[old[0].read.id()]);

        let mut next = old[..60].to_vec();
        for source in next.iter_mut().step_by(2) { source.acknowledge(&state); }
        let mut registration = register_cursor_candidate(&routing, &old, &mut next);
        let cursor = routing.cursor;
        routing.commit_registration_from(next.len(), &mut registration, &old);
        assert!(routing.cursor == cursor);
        let expected: Vec<_> = (1..60).step_by(2).collect();
        assert_eq!(routing.changed_indices(&next).as_slice(), expected.as_slice());
        assert_eq!(routing.dirty_states.as_slice(), &[next[0].read.id()]);

        for source in &mut next { source.acknowledge(&state); }
        assert!(routing.changed_indices(&next).is_empty());
        assert!(routing.dirty_states.is_empty());
    }

    #[test]
    fn candidate_dirty_budget_counts_distinct_states_not_occurrences() {
        let state = StateVersion::placement();
        let mut next: Vec<_> = (0..64).map(|index|
            MountedScrollSource::new(index, EntityId::from(index as u64 + 1), &state)
        ).collect();
        state.bump();
        let mut old = next.clone();
        for source in &mut old { source.acknowledge(&state); }
        let mut routing = MountedScrollRouting::default();
        assert!(routing.changed_indices(&old).is_empty());
        let mut registration = register_cursor_candidate(&routing, &old, &mut next);
        assert_eq!(registration.dirty_states.as_slice(), &[next[0].read.id()]);
        let cursor = routing.cursor;
        routing.commit_registration_from(next.len(), &mut registration, &old);
        assert!(routing.cursor == cursor && cursor.is_some());
        assert_eq!(routing.changed_indices(&next).len(), 64);
        assert_eq!(routing.dirty_states.len(), 1);
    }

    #[test]
    fn pending_dirty_state_is_retired_or_projected_through_new_route() {
        let states: Vec<_> = (0..33).map(|_| StateVersion::placement()).collect();
        let owner = EntityId::from(1);
        let old: Vec<_> = states[..32].iter().enumerate()
            .map(|(index, state)| MountedScrollSource::new(index, owner, state)).collect();
        let mut routing = MountedScrollRouting::default();
        assert!(routing.changed_indices(&old).is_empty());
        states[5].bump();
        states[31].bump();
        assert_eq!(routing.changed_indices(&old).as_slice(), &[5, 31]);

        let mut next = old[..31].to_vec();
        next.swap(5, 12);
        let mut registration = register_cursor_candidate(&routing, &old, &mut next);
        let cursor = routing.cursor;
        routing.commit_registration_from(next.len(), &mut registration, &old);
        assert!(routing.cursor == cursor && cursor.is_some());
        assert_eq!(routing.changed_indices(&next).as_slice(), &[12]);
        assert_eq!(routing.dirty_states.as_slice(), &[next[12].read.id()]);
        assert!(!routing.dirty_states.contains(&old[31].read.id()));
    }

    #[test]
    fn route_change_uses_three_machine_words() {
        assert_eq!(std::mem::size_of::<RouteChange>(), 3 * std::mem::size_of::<usize>());
    }

    #[test]
    fn sparse_registration_updates_only_changed_route_occurrences() {
        let states: Vec<_> = (0..32).map(|_| StateVersion::placement()).collect();
        let owner = EntityId::from(1);
        let old: Vec<_> = states.iter().enumerate()
            .map(|(index, state)| MountedScrollSource::new(index, owner, state)).collect();
        let mut routing = MountedScrollRouting::default();
        assert!(routing.changed_indices(&old).is_empty());
        let mut registration = MountedScrollRegistration::default();
        let mut next = Vec::new();
        for index in 0..32 {
            let state = &states[if index == 20 { 19 } else { index }];
            let owner = if index == 20 { EntityId::from(2) } else { owner };
            let read = StateRead::new(state);
            let previous = routing.reusable_routes(MountedSourceView::Compact(&old));
            registration.claim_with_previous(&mut next, owner, Some(&read),
                MountedScrollBinding::Row(index as u64), previous);
            next.push(MountedScrollSource::new(index, owner, state));
            registration.appended_with_previous(&mut next, index, previous);
            assert!(registration.borrowing);
        }
        assert!(registration.routes.is_empty());
        assert_eq!(registration.changes.len(), 1);
        routing.commit_registration_from(next.len(), &mut registration, &old);
        assert!(routing.exact_bindings());
        assert!(routing.index_authenticated);
        states[19].bump();
        assert_eq!(routing.changed_indices(&next).as_slice(), &[19, 20]);
        states[20].bump();
        assert_eq!(routing.changed_indices(&next).as_slice(), &[19, 20]);
    }

    #[test]
    fn shortened_borrowed_prefix_cannot_publish_retired_source_ordinals() {
        let states: Vec<_> = (0..32).map(|_| StateVersion::placement()).collect();
        let owner = EntityId::from(1);
        let old: Vec<_> = states.iter().enumerate()
            .map(|(index, state)| MountedScrollSource::new(index, owner, state)).collect();
        let mut routing = MountedScrollRouting::default();
        assert!(routing.changed_indices(&old).is_empty());

        let mut registration = MountedScrollRegistration::default();
        let mut next = old[..28].to_vec();
        let previous = routing.reusable_routes(MountedSourceView::Compact(&old));
        registration.appended_with_previous(&mut next, 0, previous);
        let read = next[0].read.clone();
        registration.claim_with_previous(&mut next, owner, Some(&read),
            MountedScrollBinding::Row(0), previous);
        assert!(registration.borrowing);
        assert!(registration.routes.is_empty());
        routing.commit_registration_from(next.len(), &mut registration, &old);
        assert!(routing.exact_bindings());
        assert!(routing.index_authenticated);
        assert_eq!(routing.index.len, 28);
        states[31].bump();
        states[5].bump();
        assert_eq!(routing.changed_indices(&next).as_slice(), &[5]);
        assert_eq!(routing.index.len, 28);
    }

    #[test]
    fn native_route_group_removal_repairs_moved_group_and_sorted_occurrences() {
        let mut routes = MountedStateRoutes::default();
        for (index, id) in [10, 20, 10, 20, 30, 30].into_iter().enumerate() {
            routes.append(id, index);
        }
        assert_eq!(routes.shared.len(), 3);
        routes.remove(10, 2);
        assert_eq!(routes.get(10), &[0]);
        assert_eq!(routes.get(20), &[1, 3]);
        assert_eq!(routes.get(30), &[4, 5]);
        assert_eq!(routes.shared.len(), 2);
        routes.insert(30, 2);
        assert_eq!(routes.get(30), &[2, 4, 5]);
        routes.remove(20, 1);
        routes.insert(10, 1);
        assert_eq!(routes.get(10), &[0, 1]);
        assert_eq!(routes.get(20), &[3]);
        assert_eq!(routes.get(30), &[2, 4, 5]);
        assert_eq!(routes.len, 6);
        let mut actual: Vec<_> = routes.iter().collect();
        actual.sort_unstable();
        assert_eq!(actual, [(10, 0), (10, 1), (20, 3), (30, 2), (30, 4), (30, 5)]);
    }

    #[test]
    fn native_route_delta_adopts_appended_and_swapped_ordinals() {
        let states: Vec<_> = (0..40).map(|_| StateVersion::placement()).collect();
        let owner = EntityId::from(1);
        let old: Vec<_> = (0..32).map(|index| MountedScrollSource::new(index, owner, &states[index])).collect();
        let mut routing = MountedScrollRouting::default();
        assert!(routing.changed_indices(&old).is_empty());

        let mut next = Vec::new();
        let mut registration = MountedScrollRegistration::default();
        for index in 0..34 {
            let state = match index { 4 => 12, 12 => 4, 32 => 7, 33 => 33, _ => index };
            let source_owner = if index == 32 { EntityId::from(2) } else { owner };
            let read = StateRead::new(&states[state]);
            let previous = routing.reusable_routes(MountedSourceView::Compact(&old));
            registration.claim_with_previous(&mut next, source_owner, Some(&read),
                MountedScrollBinding::Row(index as u64), previous);
            next.push(MountedScrollSource::new(index, source_owner, &states[state]));
            registration.appended_with_previous(&mut next, index, previous);
        }
        assert!(registration.borrowing);
        assert_eq!(registration.changes.len(), 4);
        assert!(registration.routes.is_empty());
        routing.commit_registration_from(next.len(), &mut registration, &old);
        assert!(routing.index_authenticated);
        assert!(routing.exact_bindings());
        assert_eq!(routing.index.get(StateRead::new(&states[4]).id()), &[12]);
        assert_eq!(routing.index.get(StateRead::new(&states[12]).id()), &[4]);
        assert_eq!(routing.index.get(StateRead::new(&states[7]).id()), &[7, 32]);
        assert_eq!(routing.index.get(StateRead::new(&states[33]).id()), &[33]);
        states[7].bump();
        assert_eq!(routing.changed_indices(&next).as_slice(), &[7, 32]);
        states[4].bump();
        assert_eq!(routing.changed_indices(&next).as_slice(), &[7, 12, 32]);
    }

    #[test]
    fn native_route_delta_budget_materializes_dense_candidate() {
        let states: Vec<_> = (0..32).map(|_| StateVersion::placement()).collect();
        let owner = EntityId::from(1);
        let old: Vec<_> = states.iter().enumerate()
            .map(|(index, state)| MountedScrollSource::new(index, owner, state)).collect();
        let mut routing = MountedScrollRouting::default();
        assert!(routing.changed_indices(&old).is_empty());
        let mut next = Vec::new();
        let mut registration = MountedScrollRegistration::default();
        for index in 0..32 {
            let state = &states[(index + 1) % 32];
            let previous = routing.reusable_routes(MountedSourceView::Compact(&old));
            registration.claim_with_previous(&mut next, owner, Some(&StateRead::new(state)),
                MountedScrollBinding::Row(index as u64), previous);
            next.push(MountedScrollSource::new(index, owner, state));
            registration.appended_with_previous(&mut next, index, previous);
        }
        assert!(!registration.borrowing);
        assert!(registration.changes.is_empty());
        assert_eq!(registration.routes.len, next.len());
        routing.commit_registration_from(next.len(), &mut registration, &old);
        assert!(routing.exact_bindings());
        assert!(routing.index_authenticated);
        states[0].bump();
        assert_eq!(routing.changed_indices(&next).as_slice(), &[31]);
    }

    #[test]
    fn native_route_directory_is_lazy_and_handles_many_shared_owners() {
        let state = StateVersion::placement();
        let mut sources = Vec::new();
        let mut registration = MountedScrollRegistration::default();
        for index in 0..64 {
            sources.push(MountedScrollSource::new(index, EntityId::from(index as u64 + 1), &state));
            registration.appended(&mut sources, index);
        }
        assert!(registration.routes.is_empty());
        let mut routing = MountedScrollRouting::default();
        routing.commit_registration(sources.len(), &mut registration);
        assert!(routing.index.is_empty());

        for index in 0..64 {
            registration.claim(&mut sources, EntityId::from(index as u64 + 1),
                Some(&StateRead::new(&state)), MountedScrollBinding::Row(index as u64));
        }
        assert_eq!(registration.routes.get(StateRead::new(&state).id()).len(), 64);
        assert_eq!(registration.routes.shared.len(), 1);
        assert!(matches!(&registration.routes.slots, StateRouteSlots::Inline { len: 1, .. }));
        assert_eq!(registration.routes.hash_capacity(), 0);
        routing.commit_registration(sources.len(), &mut registration);
        assert!(routing.exact_bindings());
        assert!(routing.index_authenticated);
        assert!(sources.iter().all(|source| source.binding().is_some()));
        state.bump();
        assert_eq!(routing.changed_indices(&sources).as_slice(), (0..64).collect::<Vec<_>>().as_slice());

        // A small frame keeps the allocation-free epoch route.
        sources.truncate(4);
        routing.commit_registration(sources.len(), &mut registration);
        assert!(routing.index.is_empty());
        assert_eq!(routing.changed_indices(&sources).as_slice(), &[0, 1, 2, 3]);
    }

    #[test]
    fn native_registration_transfers_all_state_routes_without_owner_scratch() {
        let states: Vec<_> = (0..32).map(|_| StateVersion::placement()).collect();
        let owner = EntityId::from(1);
        let other = EntityId::from(2);
        let mut sources = Vec::new();
        let mut registration = MountedScrollRegistration::default();
        for (index, state) in states.iter().enumerate() {
            let read = StateRead::new(state);
            registration.claim(&mut sources, owner, Some(&read), MountedScrollBinding::Row(index as u64));
            sources.push(MountedScrollSource::new(index, owner, state));
            registration.appended(&mut sources, index);
        }
        assert!(registration.inline.is_empty());
        assert!(registration.indexed.is_empty());
        assert_eq!(registration.routes.len, 32);
        // Shared state, another owner. Both capture bindings remain
        // exact. The mutation journal must route both occurrences.
        registration.claim(&mut sources, other, Some(&StateRead::new(&states[7])),
            MountedScrollBinding::View(9));
        sources.push(MountedScrollSource::new(32, other, &states[7]));
        registration.appended(&mut sources, 32);
        assert_eq!(registration.routes.get(StateRead::new(&states[7]).id()), &[7, 32]);
        assert_eq!(sources[32].binding(), Some(MountedScrollBinding::View(9)));
        let mut routing = MountedScrollRouting::default();
        routing.commit_registration(sources.len(), &mut registration);
        assert!(routing.exact_bindings());
        assert!(routing.index_authenticated);
        assert!(registration.routes.is_empty());
        states[7].bump();
        assert_eq!(routing.changed_indices(&sources).as_slice(), &[7, 32]);
        states[4].bump();
        assert_eq!(routing.changed_indices(&sources).as_slice(), &[4, 7, 32]);
    }

    #[test]
    fn native_registration_preserves_ambiguous_routes_and_rejects_incomplete_directory() {
        let states: Vec<_> = (0..32).map(|_| StateVersion::placement()).collect();
        let owner = EntityId::from(1);
        let mut sources: Vec<_> = states.iter().enumerate()
            .map(|(index, state)| MountedScrollSource::new(index, owner, state)).collect();
        let mut registration = MountedScrollRegistration::default();
        registration.claim(&mut sources, owner, Some(&StateRead::new(&states[7])),
            MountedScrollBinding::Row(7));
        sources.push(MountedScrollSource::new(32, owner, &states[7]));
        registration.appended(&mut sources, 32);
        assert!(sources[7].binding().is_none());
        let mut routing = MountedScrollRouting::default();
        routing.commit_registration(sources.len(), &mut registration);
        assert!(!routing.exact_bindings());
        assert!(routing.index_authenticated);
        states[7].bump();
        assert_eq!(routing.changed_indices(&sources).as_slice(), &[7, 32]);

        registration.claim(&mut sources, owner, Some(&StateRead::new(&states[8])),
            MountedScrollBinding::Row(8));
        registration.invalidate();
        sources.push(MountedScrollSource::new(33, owner, &states[7]));
        registration.appended(&mut sources, 33);
        routing.commit_registration(sources.len(), &mut registration);
        assert!(!routing.index_authenticated);
        assert!(routing.index.is_empty());

        // Membership and read invalidation are independent: the appended
        // occurrence observed the current version, while the two older
        // reads are still stale. Rebuilding routes must include all three
        // without treating the fresh snapshot as dirty.
        assert_eq!(sources[33].read.status(), StateReadStatus::Unchanged);
        assert_eq!(routing.changed_indices(&sources).as_slice(), &[7, 32]);
        assert!(routing.index_authenticated);
        assert!(!routing.exact_bindings());
        assert_eq!(routing.index.len, sources.len());
        assert_eq!(routing.index.get(sources[33].read.id()), &[7, 32, 33]);
        assert!(routing.cursor.is_some());
        assert_eq!(routing.changed_indices(&sources).as_slice(), &[7, 32]);

        // A subsequent mutation invalidates every occurrence, including
        // the newly registered one, through the rebuilt directory.
        states[7].bump();
        assert_eq!(routing.changed_indices(&sources).as_slice(), &[7, 32, 33]);
    }

    #[test]
    fn mounted_capture_registration_handles_both_orders_and_late_duplicates() {
        for count in [4, 64] {
            let states: Vec<_> = (0..count).map(|_| StateVersion::placement()).collect();
            let owner = EntityId::from(1);
            let mut sources = Vec::new();
            let mut registration = MountedScrollRegistration::default();
            for (index, state) in states.iter().enumerate() {
                let binding = MountedScrollBinding::Row(index as u64);
                let read = StateRead::new(state);
                if index % 2 == 0 {
                    registration.claim(&mut sources, owner, Some(&read), binding);
                }
                sources.push(MountedScrollSource::new(index, owner, state));
                registration.appended(&mut sources, index);
                if index % 2 != 0 {
                    registration.claim(&mut sources, owner, Some(&read), binding);
                }
                assert_eq!(sources[index].binding(), Some(binding));
            }
            assert!(registration.finish().0);

            // Replay preserves listener ownership, but not the new
            // frame's capture admission. Duplicate registration is
            // detected even when it arrives after a successful match.
            let mut candidate = Vec::new();
            carry_scroll_sources(&sources, &mut candidate, 0..count, 1);
            registration.appended(&mut candidate, 0);
            assert!(candidate.iter().all(|source| source.binding().is_none()));
            let read = StateRead::new(&states[1]);
            registration.claim(&mut candidate, owner, Some(&read), MountedScrollBinding::View(8));
            assert_eq!(candidate[1].binding(), Some(MountedScrollBinding::View(8)));
            candidate.push(MountedScrollSource::new(count + 1, owner, &states[1]));
            registration.appended(&mut candidate, count);
            assert!(candidate[1].binding().is_none());
            assert!(!registration.finish().0);

            // An unrelated owner sharing a version is not ambiguous.
            let mut candidate = vec![MountedScrollSource::new(0, owner, &states[0]),
                MountedScrollSource::new(1, EntityId::from(2), &states[0])];
            registration.claim(&mut candidate, owner, Some(&StateRead::new(&states[0])),
                MountedScrollBinding::Row(0));
            assert!(registration.finish().0);

            // A capture from before an intervening write must not bind.
            let mut candidate = Vec::new();
            registration.claim(&mut candidate, owner, Some(&StateRead::new(&states[2])),
                MountedScrollBinding::Row(1));
            states[2].bump();
            candidate.push(MountedScrollSource::new(0, owner, &states[2]));
            registration.appended(&mut candidate, 0);
            assert!(!registration.finish().0);
            assert!(candidate[0].binding().is_none());

            // Missing listener and multiple capture claims revoke exact
            // routing; no speculative state leaks into the next frame.
            registration.claim(&mut [], owner, Some(&read), MountedScrollBinding::Row(1));
            assert!(!registration.finish().0);
            let mut candidate = vec![MountedScrollSource::new(0, owner, &states[1])];
            registration.claim(&mut candidate, owner, Some(&read), MountedScrollBinding::Row(1));
            registration.claim(&mut candidate, owner, Some(&read), MountedScrollBinding::View(1));
            assert!(!registration.finish().0);
            assert!(registration.finish().0);
        }
    }

    #[test]
    fn sparse_mounted_routes_survive_listener_relocation_and_acknowledgement() {
        let states: Vec<_> = (0..64).map(|_| StateVersion::placement()).collect();
        let owner = EntityId::from(1);
        let sources: Vec<_> = states.iter().enumerate()
            .map(|(index, state)| MountedScrollSource::new(index, owner, state)).collect();
        let mut routing = MountedScrollRouting::default();
        assert!(routing.changed_indices(&sources).is_empty());
        states[7].bump();
        assert_eq!(routing.changed_indices(&sources).as_slice(), &[7]);

        let mut candidate = Vec::new();
        carry_scroll_sources(&sources, &mut candidate, 0..64, 1);
        let plan = super::super::RecordSplicePlan::new(64, 1, &[(0..0, 0..1)]).unwrap();
        assert!(candidate.iter().zip(&sources)
            .all(|(next, previous)| next.matches_relocated(previous, &plan)));
        candidate[7].acknowledge(&states[7]);
        routing.acknowledge_all();

        states[41].bump();
        assert_eq!(routing.changed_indices(&candidate).as_slice(), &[41]);
        assert_eq!(routing.changed_indices(&candidate).as_slice(), &[41]);
    }

    #[test]
    fn native_mounted_listener_identity_survives_splice_and_rebinds_on_replay() {
        use crate::{MouseDownEvent, window::hitbox::MouseListener};
        let states: Vec<_> = (0..4).map(|_| StateVersion::placement()).collect();
        let owner = EntityId::from(1);
        let mut old = MouseListenerStore::default();
        let mut sources = Vec::new();
        for index in 0..130 {
            if index == 0 || index == 40 || index == 100 {
                let identity = old.next_occurrence();
                let state = if index == 0 { 0 } else if index == 40 { 1 } else { 3 };
                sources.push(MountedScrollSource::new_native(identity, owner, &states[state]));
                if index == 40 {
                    // Distinct state occurrences may share a wheel callback.
                    assert_eq!(old.next_occurrence(), identity);
                    sources.push(MountedScrollSource::new_native(identity, owner, &states[2]));
                }
            }
            old.push(MouseListener::new::<MouseDownEvent>(Box::new(|_, _, _, _| {})));
        }
        old.freeze();
        assert_eq!(mounted_source_range(MountedSourceView::Compact(&sources), &old, 20..30), Some(1..1));
        assert_eq!(mounted_source_range(MountedSourceView::Compact(&sources), &old, 40..41), Some(1..3));

        let mut next = MouseListenerStore::default();
        next.share_boundary(&old, 0..20);
        next.share_boundary_replacement(&old, 0..5);
        next.share_boundary(&old, 30..130);
        next.freeze();
        assert_eq!(sources.iter().map(|source| source.listener_position(&next)).collect::<Vec<_>>(),
            vec![Some(0), Some(35), Some(35), Some(95)]);
        assert_eq!(mounted_source_range(MountedSourceView::Compact(&sources), &next, 35..36), Some(1..3));

        // Normal replay owns fresh callback identities, including a
        // replay of a span already present in the same target store.
        let mut replayed_mouse = MouseListenerStore::default();
        let mut replayed = Vec::new();
        for _ in 0..2 {
            replay_scroll_sources(MountedSourceView::Compact(&sources), &next, &mut replayed, &mut replayed_mouse, 35..36);
            replayed_mouse.share(&next, 35..36);
        }
        assert_eq!(replayed.len(), 4);
        assert_eq!(replayed.iter().map(|source| source.listener_position(&replayed_mouse)).collect::<Vec<_>>(),
            vec![Some(0), Some(0), Some(1), Some(1)]);
        assert_ne!(replayed[0].listener, sources[1].listener);
        assert_ne!(replayed[0].listener, replayed[2].listener);
        assert_eq!(replayed[0].listener, replayed[1].listener);
        states[2].bump();
        assert!(replayed[0].unchanged());
        assert!(!replayed[1].unchanged());
        assert!(replayed[2].unchanged());
        assert!(!replayed[3].unchanged());
    }

    #[test]
    fn mounted_scroll_sources_follow_replayed_listener_spans() {
        let state = StateVersion::default();
        let owner = EntityId::from(1);
        let source = vec![
            MountedScrollSource::new(2, owner, &state),
            MountedScrollSource::new(5, owner, &state),
            MountedScrollSource::new(9, owner, &state),
        ];
        let mut target = Vec::new();
        carry_scroll_sources(&source, &mut target, 3..9, 11);
        assert_eq!(target.len(), 1);
        assert_eq!(target[0].listener, MountedListener::Fixture(13));
        state.bump();
        assert_eq!(target[0].read.status(), StateReadStatus::Changed);
    }

    #[test]
    fn nested_scopes_restore_outer_capture() {
        let a = StateVersion::default();
        let b = StateVersion::default();
        let mut outer = AppDependencies::default();
        let outer_scope = outer.begin_state_reads();
        a.read();
        let mut inner = AppDependencies::default();
        let inner_scope = inner.begin_state_reads();
        b.read();
        drop(inner_scope);
        assert_eq!(inner.into_sets()[&None].states.len(), 1);
        b.read();
        drop(outer_scope);
        assert_eq!(outer.into_sets()[&None].states.len(), 2);
    }
}
