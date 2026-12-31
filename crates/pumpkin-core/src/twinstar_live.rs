use super::{attachment::Attachment, inventory::Slots};
use crate::block::entities::BlockEntity;
use arc_swap::ArcSwapOption;
use crossbeam::queue::SegQueue;
use pumpkin_util::math::position::BlockPos;
use rustc_hash::FxHashMap;
use std::sync::{
    Arc, Weak,
    atomic::{AtomicBool, Ordering},
};

type Entity = Arc<dyn BlockEntity>;
type Entries = FxHashMap<BlockPos, Entity>;

#[derive(Default)]
pub(super) struct Signal(ArcSwapOption<Subscription>);

#[derive(Default)]
struct Changes {
    pending: SegQueue<BlockPos>,
    saturated: AtomicBool,
}

impl Changes {
    fn push(&self, pos: BlockPos) {
        if self.pending.len() >= 1024 {
            self.saturated.store(true, Ordering::Release);
        } else {
            self.pending.push(pos);
        }
    }
}

struct Subscription {
    position: BlockPos,
    queued: AtomicBool,
    ready: Weak<Changes>,
}

impl Signal {
    pub(super) fn wake(&self) {
        if let Some(sub) = self.0.load().as_deref()
            && !sub.queued.swap(true, Ordering::AcqRel)
            && let Some(queue) = sub.ready.upgrade()
        {
            queue.push(sub.position);
        }
    }

    fn take(&self) -> bool {
        self.0
            .load()
            .as_deref()
            .is_some_and(|sub| sub.queued.swap(false, Ordering::AcqRel))
    }

    fn bind(&self, position: BlockPos, ready: &Arc<Changes>) {
        self.0.store(Some(Arc::new(Subscription {
            position,
            queued: AtomicBool::new(false),
            ready: Arc::downgrade(ready),
        })));
    }
}

#[derive(Default)]
struct Registered {
    entries: Entries,
    ready: Arc<Changes>,
}

#[derive(Default)]
pub struct ChunkEntities {
    ordinary: Entries,
    registered: Option<Box<Registered>>,
}

fn inventory(entity: &Entity) -> Option<&Slots> {
    entity
        .as_any()
        .downcast_ref::<Attachment>()?
        .slots
        .as_deref()
}

/// Called after the terrain has left the public chunk map, before its last snapshot.
pub(crate) fn close_inventories(entities: &[Entity]) {
    for slots in entities.iter().filter_map(inventory) {
        slots.detach();
    }
}

impl ChunkEntities {
    pub(crate) fn snapshot(&self) -> (Vec<Entity>, usize) {
        let mut batch = Vec::with_capacity(self.len());
        batch.extend(self.ordinary.values().cloned());
        let first = batch.len();
        if let Some(group) = &self.registered {
            batch.extend(group.entries.values().cloned());
        }
        (batch, first)
    }

    /// An unwatched but still loaded chunk remains writable through the plugin API.
    pub(crate) fn for_unwatch(&self) -> Vec<Entity> {
        self.ordinary.values().cloned().collect()
    }

    pub fn get(&self, pos: &BlockPos) -> Option<&Entity> {
        self.ordinary
            .get(pos)
            .or_else(|| self.registered.as_ref()?.entries.get(pos))
    }

    pub fn contains_key(&self, pos: &BlockPos) -> bool {
        self.get(pos).is_some()
    }

    pub fn len(&self) -> usize {
        self.ordinary.len()
            + self
                .registered
                .as_ref()
                .map_or(0, |more| more.entries.len())
    }

    pub fn is_empty(&self) -> bool {
        self.ordinary.is_empty() && self.registered.is_none()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&BlockPos, &Entity)> {
        self.ordinary
            .iter()
            .chain(self.registered.iter().flat_map(|more| more.entries.iter()))
    }

    pub fn keys(&self) -> impl Iterator<Item = &BlockPos> {
        self.iter().map(|(pos, _)| pos)
    }

    pub fn values(&self) -> impl Iterator<Item = &Entity> {
        self.iter().map(|(_, entity)| entity)
    }

    pub fn insert(&mut self, pos: BlockPos, entity: Entity) -> Option<Entity> {
        if let Some(attachment) = entity.as_any().downcast_ref::<Attachment>() {
            let group = self.registered.get_or_insert_with(Box::default);
            if let Some(slots) = &attachment.slots {
                slots.signal.bind(pos, &group.ready);
                if slots.dirty() || slots.comparator_dirty() {
                    slots.signal.wake();
                }
            }
            let previous = group.entries.insert(pos, entity);
            previous.or_else(|| self.ordinary.remove(&pos))
        } else {
            let previous = self.ordinary.insert(pos, entity);
            previous.or_else(|| self.remove_registered(&pos))
        }
    }

    fn remove_registered(&mut self, pos: &BlockPos) -> Option<Entity> {
        let group = self.registered.as_mut()?;
        let removed = group.entries.remove(pos)?;
        if group.entries.is_empty() {
            self.registered = None;
        }
        Some(removed)
    }

    pub fn remove(&mut self, pos: &BlockPos) -> Option<Entity> {
        self.ordinary
            .remove(pos)
            .or_else(|| self.remove_registered(pos))
    }

    pub(crate) fn collect_changes(&self, out: &mut Vec<Entity>) {
        out.extend(self.ordinary.values().cloned());
        let Some(group) = &self.registered else {
            return;
        };
        let scan = group.ready.saturated.swap(false, Ordering::AcqRel);
        for _ in 0..group.ready.pending.len() {
            let Some(pos) = group.ready.pending.pop() else {
                break;
            };
            if !scan
                && let Some(entity) = group.entries.get(&pos)
                && let Some(slots) = inventory(entity)
                && slots.signal.take()
            {
                out.push(Arc::clone(entity));
            }
        }
        if scan {
            out.extend(
                group
                    .entries
                    .values()
                    .filter(|entity| inventory(entity).is_some_and(|slots| slots.signal.take()))
                    .cloned(),
            );
        }
    }
}
