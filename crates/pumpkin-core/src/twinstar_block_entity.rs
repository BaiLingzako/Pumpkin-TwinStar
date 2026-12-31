use super::inventory::Slots;
use crate::{block::entities::BlockEntity, world::World};
use arc_swap::ArcSwap;
use pumpkin_data::{Block, BlockStateId, extra_blocks};
use pumpkin_nbt::{NbtCompound, tag::NbtTag};
use pumpkin_util::math::{position::BlockPos, vector2::Vector2};
use pumpkin_world::{
    chunk::{ChunkData, io::Dirtiable},
    world::BlockFlags,
};
use std::{
    any::Any,
    borrow::Cow,
    collections::HashMap,
    sync::{Arc, Mutex},
};

type Field = Option<Arc<NbtCompound>>;

struct Snapshot {
    revision: i64,
    data: Field,
    sync: Field,
}

fn field(value: NbtCompound) -> Field {
    (!value.is_empty()).then(|| Arc::new(value))
}

fn replace(tag: &mut NbtCompound, name: &str, old: &Field) -> Result<(Field, bool), String> {
    let Some(value) = tag.child_tags.remove(name) else {
        return Ok((old.clone(), false));
    };
    let NbtTag::Compound(value) = value else {
        return Err(format!("expected compound {name}"));
    };
    if old
        .as_deref()
        .map_or_else(|| value.is_empty(), |before| before == &value)
    {
        Ok((old.clone(), false))
    } else {
        Ok((field(value), true))
    }
}

fn revision() -> i64 {
    uuid::Uuid::new_v4().as_u64_pair().1 as i64
}

fn packet(sync: Option<&NbtCompound>) -> NbtCompound {
    let mut tag = NbtCompound::new();
    tag.put_compound("sync", sync.cloned().unwrap_or_default());
    tag
}

pub(crate) fn initial(kind: Option<&str>, tag: &NbtCompound) -> Option<(usize, NbtCompound)> {
    let block = extra_blocks::entity_key(kind?)?;
    Some((
        usize::from(block.block_entity_type),
        packet(tag.get_compound("sync")),
    ))
}

pub(crate) struct Attachment {
    block: &'static Block,
    position: BlockPos,
    state: ArcSwap<Snapshot>,
    pub(super) slots: Option<Arc<Slots>>,
    writer: Mutex<()>,
}

impl Attachment {
    pub(crate) fn load(
        &self,
        world: &World,
        entity: &Arc<dyn BlockEntity>,
        source: &NbtCompound,
    ) -> Option<bool> {
        let pos = self.position.0;
        let same = source.get_int("x") == Some(pos.x)
            && source.get_int("y") == Some(pos.y)
            && source.get_int("z") == Some(pos.z);
        let mut tag = source.clone();
        if !same || tag.get("revision").is_none() {
            tag.put_long("revision", self.state.load().revision);
        }
        for key in ["data", "sync"] {
            if tag.get(key).is_none() {
                tag.put_compound(key, NbtCompound::new());
            }
        }
        if let Some(slots) = &self.slots {
            slots.prepare_import(&mut tag, same);
        }
        publish(world, entity, self, &mut tag).ok()
    }

    pub(crate) fn saved_inventory_is_newer(&self, saved: &NbtCompound, tag: &NbtCompound) -> bool {
        self.slots.is_some()
            && saved.get_long("revision") == tag.get_long("revision")
            && Slots::saved_after(saved, tag)
    }

    pub(crate) fn is_current(&self, tag: &NbtCompound) -> bool {
        tag.get_long("revision") == Some(self.state.load().revision)
    }

    fn new(
        block: &'static Block,
        position: BlockPos,
        tag: Option<&NbtCompound>,
        state: Snapshot,
    ) -> Self {
        let slots = Slots::with_access(
            extra_blocks::inventory_size(block.id),
            tag,
            state.revision,
            extra_blocks::inventory_access(block.id),
        );
        if tag.is_some()
            && extra_blocks::wake_mask(block.id) & extra_blocks::Wake::Inventory as u8 != 0
            && let Some(slots) = &slots
        {
            slots.recheck_loaded();
        }
        Self {
            block,
            position,
            slots,
            state: ArcSwap::from_pointee(state),
            writer: Mutex::new(()),
        }
    }

    fn read(block: &'static Block, pos: BlockPos, tag: &NbtCompound) -> Self {
        Self::new(
            block,
            pos,
            Some(tag),
            Snapshot {
                revision: tag.get_long("revision").unwrap_or_else(revision),
                data: tag.get_compound("data").cloned().and_then(field),
                sync: tag.get_compound("sync").cloned().and_then(field),
            },
        )
    }
}

pub(crate) fn restore(tag: &NbtCompound, pos: BlockPos) -> Option<Arc<dyn BlockEntity>> {
    let block = extra_blocks::entity_key(tag.get_string("id")?)?;
    Some(Arc::new(Attachment::read(block, pos, tag)))
}

pub(crate) fn create(number: u16, pos: BlockPos) -> Option<Arc<dyn BlockEntity>> {
    let block = extra_blocks::entity_block(number)?;
    Some(Arc::new(Attachment::new(
        block,
        pos,
        None,
        Snapshot {
            revision: revision(),
            data: None,
            sync: None,
        },
    )))
}

impl BlockEntity for Attachment {
    fn resource_location(&self) -> &'static str {
        self.block.name
    }
    fn get_id(&self) -> u32 {
        u32::from(self.block.block_entity_type)
    }
    fn get_position(&self) -> BlockPos {
        self.position
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn from_nbt(tag: &NbtCompound, pos: BlockPos) -> Self {
        let block = tag
            .get_string("id")
            .and_then(extra_blocks::entity_key)
            .expect("registered block entity type");
        Self::read(block, pos, tag)
    }
    fn write_nbt(&self, nbt: &mut NbtCompound) {
        let state = match &self.slots {
            Some(slots) => slots.snapshot(nbt, || self.state.load()),
            None => self.state.load(),
        };
        nbt.put_long("revision", state.revision);
        nbt.put_compound("data", state.data.as_deref().cloned().unwrap_or_default());
        nbt.put_compound("sync", state.sync.as_deref().cloned().unwrap_or_default());
    }
    fn remove_components_from_tag(&self, nbt: &mut NbtCompound) {
        nbt.child_tags.retain(|key, _| key.as_ref() == "sync");
    }
    fn chunk_data_nbt(&self) -> Option<NbtCompound> {
        Some(packet(self.state.load().sync.as_deref()))
    }
    fn get_inventory(self: Arc<Self>) -> Option<Arc<dyn pumpkin_inventory::Inventory>> {
        Some(self.slots.clone()?)
    }
    fn on_block_replaced(self: Arc<Self>, world: &Arc<World>, position: &BlockPos) {
        let Some(slots) = &self.slots else {
            return;
        };
        let pos = position.0;
        for stack in slots.take_on_replacement().into_vec() {
            if !stack.is_empty() {
                world.scatter_stack(f64::from(pos.x), f64::from(pos.y), f64::from(pos.z), stack);
            }
        }
    }
    fn set_removed(&self, _world: &World) {
        if let Some(slots) = &self.slots {
            slots.detach();
        }
    }
    fn is_dirty(&self) -> bool {
        self.slots.as_ref().is_some_and(|slots| slots.dirty())
    }
    fn has_unsaved_changes(&self, saved: &NbtCompound) -> bool {
        !self.is_current(saved)
            || self
                .slots
                .as_ref()
                .is_some_and(|slots| slots.unsaved(saved))
    }
    fn clear_dirty(&self) {
        if let Some(slots) = &self.slots {
            slots.clear_dirty();
        }
    }
    fn is_comparator_dirty(&self) -> bool {
        self.slots
            .as_ref()
            .is_some_and(|slots| slots.comparator_dirty())
    }
    fn clear_comparator_dirty(&self) {
        if let Some(slots) = &self.slots {
            slots.clear_comparator_dirty();
        }
    }
}

pub(crate) fn picked(
    block: &Block,
    item: &pumpkin_data::item_stack::ItemStack,
) -> Option<NbtCompound> {
    if block.id.as_u16() < pumpkin_data::BlockId::COUNT
        || !block.has_block_entity()
        || item.is_empty()
    {
        return None;
    }
    let data =
        item.get_data_component::<pumpkin_data::data_component_impl::BlockEntityDataImpl>()?;
    let tag = &data.nbt;
    if tag.get_string("id").is_some_and(|key| key != block.name) {
        return None;
    }
    let sync = tag.get_compound("sync")?;
    Some(packet(Some(sync)))
}

pub(crate) struct Prepared {
    entity: Arc<Attachment>,
    tag: NbtCompound,
}

impl Prepared {
    pub(crate) fn new(block: &'static Block, pos: BlockPos, initial: Option<&NbtCompound>) -> Self {
        let stamp = revision();
        let mut tag = initial.cloned().unwrap_or_default();
        tag.put_string("id", block.name.to_owned());
        tag.put_int("x", pos.0.x);
        tag.put_int("y", pos.0.y);
        tag.put_int("z", pos.0.z);
        tag.put_long("revision", stamp);
        for key in ["data", "sync"] {
            if tag.get(key).is_none() {
                tag.put_compound(key, NbtCompound::new());
            }
        }
        if extra_blocks::inventory_size(block.id) > 0 {
            tag.put_long("inventory_revision", stamp);
            if tag.get("Items").is_none() {
                tag.put_list("Items", Vec::new());
            }
        }
        let state = Snapshot {
            revision: stamp,
            data: tag.get_compound("data").cloned().and_then(field),
            sync: tag.get_compound("sync").cloned().and_then(field),
        };
        let entity = Arc::new(Attachment::new(block, pos, initial.map(|_| &tag), state));
        Self { entity, tag }
    }

    pub(crate) fn install(self, world: &World, chunk: &ChunkData) -> Arc<dyn BlockEntity> {
        let pos = self.entity.position;
        let mut pending = chunk
            .pending_block_entities
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut live = world
            .block_entities
            .entry(pos.chunk_position())
            .or_default();
        pending.insert(pos, self.tag);
        live.insert(pos, self.entity.clone());
        chunk
            .block_entity_snapshot_revision
            .fetch_add(1, std::sync::atomic::Ordering::Release);
        chunk.mark_dirty(true);
        self.entity
    }
}

pub(crate) fn place(world: &World, entity: Arc<dyn BlockEntity>) {
    let Some(attachment) = entity.as_any().downcast_ref::<Attachment>() else {
        return;
    };
    let pos = attachment.position;
    let (key, local) = pos.chunk_and_chunk_relative_position();
    let mut tag = NbtCompound::new();
    attachment.write_internal(&mut tag);
    let installed = world
        .level
        .read_chunk_sync(&key, |chunk| {
            let y = usize::try_from(local.y.checked_sub(chunk.section.min_y)?).ok()?;
            let sections = chunk
                .section
                .block_sections
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let state = sections
                .get(y / 16)?
                .get(local.x as usize, y % 16, local.z as usize);
            if state.to_block() != attachment.block {
                return None;
            }
            let mut pending = chunk
                .pending_block_entities
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if pending.contains_key(&pos) {
                return None;
            }
            let mut live = world.block_entities.entry(key).or_default();
            if live.contains_key(&pos) {
                return None;
            }
            live.insert(pos, entity.clone());
            pending.insert(pos, tag);
            chunk
                .block_entity_snapshot_revision
                .fetch_add(1, std::sync::atomic::Ordering::Release);
            chunk.mark_dirty(true);
            Some(())
        })
        .flatten();
    if installed.is_some() {
        world.broadcast_block_entity_update(key, pos, attachment);
    }
}

pub fn write_chunk(
    world: &Arc<World>,
    chunk: &ChunkData,
    relative: BlockPos,
    state: BlockStateId,
) -> Result<(), &'static str> {
    const STALE: &str = "Chunk unloaded";
    let x = relative.0.x;
    let y = relative.0.y;
    let z = relative.0.z;
    let pos = BlockPos::new(chunk.x * 16 + x, y, chunk.z * 16 + z);
    if !world.is_in_build_limit(pos) {
        return Err("Outside world bounds");
    }
    if state.as_u16() < BlockStateId::COUNT {
        let old = world
            .level
            .read_chunk_sync(&pos.chunk_position(), |live| {
                if !std::ptr::eq(live.as_ref(), chunk) {
                    return Err(STALE);
                }
                let replaced =
                    chunk.set_block_absolute_y_if(x as usize, y, z as usize, state, |old| {
                        old.as_u16() < BlockStateId::COUNT
                    });
                if replaced.is_some_and(|old| old != state) {
                    chunk.mark_dirty(true);
                }
                Ok(replaced)
            })
            .ok_or(STALE)??;
        if let Some(old) = old {
            if old != state {
                world.register_block_change(pos, state);
            }
            return Ok(());
        }
    }
    let flags = BlockFlags::UPDATE_KNOWN_SHAPE
        | BlockFlags::SKIP_DROPS
        | BlockFlags::SKIP_BLOCK_ENTITY_REPLACED_CALLBACK
        | BlockFlags::SKIP_BLOCK_ADDED_CALLBACK;
    let old = world
        .set_block_in_loaded_chunk(chunk, &pos, state, flags)
        .ok_or(STALE)?;
    if old != state {
        world.register_block_change(pos, state);
    }
    Ok(())
}

pub fn entries(world: &World, chunk: &ChunkData) -> impl Iterator<Item = (BlockPos, String)> {
    let key = Vector2::new(chunk.x, chunk.z);
    let names = world
        .level
        .read_chunk_sync(&key, |active| {
            if !std::ptr::eq(active.as_ref(), chunk) {
                return HashMap::new();
            }
            let saved = active
                .pending_block_entities
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut names: HashMap<BlockPos, Cow<'static, str>> = world
                .block_entities
                .get(&key)
                .map(|live| {
                    live.iter()
                        .map(|(pos, be)| (*pos, Cow::Borrowed(be.resource_location())))
                        .collect()
                })
                .unwrap_or_default();
            for (pos, tag) in saved.iter() {
                if let Some(id) = tag.get_string("id") {
                    names
                        .entry(*pos)
                        .or_insert_with(|| Cow::Owned(id.to_owned()));
                }
            }
            names
        })
        .unwrap_or_default();
    names.into_iter().map(|(pos, key)| {
        let key = if key.contains(':') {
            key.into_owned()
        } else {
            format!("minecraft:{key}")
        };
        (pos, key)
    })
}

pub fn apply(world: &World, pos: BlockPos, nbt: &mut NbtCompound) -> Option<Result<(), String>> {
    let key = nbt.get_string("id").unwrap_or_default();
    let block = extra_blocks::entity_key(key);
    let current = world.get_block(&pos);
    if block.is_none() && current.id.as_u16() < pumpkin_data::BlockId::COUNT {
        return None;
    }
    Some(write(world, pos, current, block, nbt))
}

fn write(
    world: &World,
    pos: BlockPos,
    current: &Block,
    block: Option<&Block>,
    tag: &mut NbtCompound,
) -> Result<(), String> {
    if block != Some(current) {
        return Err("block entity key does not match the block".into());
    }
    let entity = world.get_block_entity(&pos).ok_or("missing block entity")?;
    let attachment = entity
        .as_any()
        .downcast_ref::<Attachment>()
        .filter(|e| e.block == current)
        .ok_or("block entity type changed")?;
    publish(world, &entity, attachment, tag).map(|_| ())
}

fn publish(
    world: &World,
    entity: &Arc<dyn BlockEntity>,
    attachment: &Attachment,
    tag: &mut NbtCompound,
) -> Result<bool, String> {
    let pos = attachment.position;
    let _writer = attachment
        .writer
        .try_lock()
        .map_err(|_| "concurrent block entity write")?;
    let previous = attachment.state.load_full();
    if tag.get("revision").is_some() && tag.get_long("revision") != Some(previous.revision) {
        return Err("stale block entity revision".into());
    }

    let items = tag.get("Items").is_some();
    if attachment.slots.is_none() && (items || tag.get("inventory_revision").is_some()) {
        return Err("block has no inventory".into());
    }
    if !items && tag.get("data").is_none() && tag.get("sync").is_none() {
        return Err("expected data, sync or Items".into());
    }
    let (data, changed) = replace(tag, "data", &previous.data)?;
    let (sync, visible) = replace(tag, "sync", &previous.sync)?;
    let commit = |moved: bool| {
        if !visible && !changed && !moved {
            return false;
        }
        attachment.state.store(Arc::new(Snapshot {
            revision: previous.revision.wrapping_add(1),
            data,
            sync,
        }));
        true
    };
    let mut desired = attachment
        .slots
        .as_deref()
        .map(|slots| slots.prepare_write(tag))
        .transpose()?
        .flatten();
    let chunk_pos = pos.chunk_position();
    let updated = world
        .level
        .read_chunk_sync(&chunk_pos, |chunk| -> Result<bool, String> {
            let live = world
                .block_entities
                .get(&chunk_pos)
                .ok_or("detached block entity")?;
            if !live.get(&pos).is_some_and(|e| Arc::ptr_eq(e, entity)) {
                return Err("detached block entity".into());
            }
            let updated = match &attachment.slots {
                Some(slots) => slots.apply_prepared(tag, &mut desired, commit)?,
                None => commit(false),
            };
            if updated {
                chunk.mark_dirty(true);
            }
            Ok(updated)
        })
        .ok_or("unloaded chunk")??;
    if !updated {
        return Ok(false);
    }
    let mut nbt = NbtCompound::new();
    attachment.write_internal(&mut nbt);
    if world.store_block_entity_nbt(pos, nbt, Some(entity)) && visible {
        world.broadcast_block_entity_update(chunk_pos, pos, attachment);
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{block::entities::hopper::HopperBlockEntity, twinstar::live::ChunkEntities};
    use pumpkin_data::{item::Item, item_stack::ItemStack};
    use pumpkin_inventory::Inventory;

    fn stored(pos: BlockPos, size: u16) -> Arc<Attachment> {
        let mut tile = Attachment::read(&Block::CLAY, pos, &NbtCompound::new());
        tile.slots = Slots::new(size, None, 1);
        Arc::new(tile)
    }

    #[tokio::test]
    #[ignore = "run separately because it installs a process-wide block registry"]
    async fn seeded_block_placement_preserves_private_slots_only_for_world_copies() {
        use pumpkin_data::data_component_impl::BlockEntityDataImpl;
        let key = "fixture:carrier";
        let spec: extra_blocks::Spec =
            serde_json::from_str(r#"{"properties":[],"entity":true,"slots":3}"#).unwrap();
        extra_blocks::install(&[(key.to_owned(), spec)].into(), |_| false).unwrap();
        let block = extra_blocks::entity_key(key).unwrap();
        let state = block.default_state.id;
        let folder = tempfile::tempdir().unwrap();
        let world = crate::entity::ai::test_support::world(&folder);
        let chunk = ChunkData::empty_sync(0, 0);
        let pos = BlockPos::new(1, 64, 1);
        let coord = pos.chunk_position();
        world.level.loaded_chunks.insert(coord, chunk.clone());
        let flags =
            BlockFlags::SKIP_BLOCK_ADDED_CALLBACK | BlockFlags::SKIP_BLOCK_ENTITY_REPLACED_CALLBACK;
        let source = stored(BlockPos::new(2, 64, 1), 3);
        source
            .slots
            .as_ref()
            .unwrap()
            .set_stack(1, ItemStack::new(13, &Item::CARROT));
        let mut tag = NbtCompound::new();
        source.write_nbt(&mut tag);
        let mut visible = NbtCompound::new();
        visible.put_int("index", 12);
        tag.put_compound("sync", visible.clone());
        let mut private = NbtCompound::new();
        private.put_int("phase", 7);
        tag.put_compound("data", private.clone());
        tag.put_string("id", key.to_owned());

        let set = |nbt: &NbtCompound| {
            world
                .set_block_with_data_if(&pos, state, flags, Some(nbt), |old| {
                    old == BlockStateId::AIR
                })
                .unwrap()
        };
        set(&tag);
        let old = world.get_block_entity(&pos).unwrap();
        let slots = old.clone().get_inventory().unwrap();
        assert_eq!(slots.get_stack(1).item_count, 13);
        let saved = chunk.pending_block_entities.lock().unwrap()[&pos].clone();
        assert_eq!(saved.get_compound("data"), Some(&private));
        assert_eq!(saved.get_compound("sync"), Some(&visible));
        for name in ["revision", "inventory_revision"] {
            assert_ne!(saved.get_long(name), tag.get_long(name));
        }
        assert_eq!(saved.get_int("x"), Some(1));

        let mut item = ItemStack::new(1, &Item::CLAY);
        item.set_data_component(BlockEntityDataImpl { nbt: tag });
        let picked = picked(block, &item).unwrap();
        assert_eq!(picked.child_tags.len(), 1);
        world.set_block_state(&pos, BlockStateId::AIR, flags);
        set(&picked);
        let new = world.get_block_entity(&pos).unwrap();
        assert!(!Arc::ptr_eq(&old, &new));
        let slots = new.clone().get_inventory().unwrap();
        assert!(slots.is_empty());
        slots.set_stack(2, ItemStack::new(9, &Item::APPLE));
        world.add_block_entity(old);
        assert!(Arc::ptr_eq(&new, &world.get_block_entity(&pos).unwrap()));
        assert_eq!(slots.get_stack(2).item_count, 9);
        let mut result = NbtCompound::new();
        new.write_nbt(&mut result);
        assert_eq!(result.get_compound("sync"), Some(&visible));
        assert!(result.get_compound("data").unwrap().is_empty());

        let next = BlockPos::new(2, 64, 1);
        write_chunk(&world, &chunk, next, state).unwrap();
        world.level.loaded_chunks.remove(&coord);
        world.block_entities.remove(&coord);
        let pending = chunk.pending_block_entities.lock().unwrap();
        let restored = restore(&pending[&next], next).unwrap();
        assert!(restored.get_inventory().unwrap().is_empty());
    }

    #[tokio::test]
    async fn delayed_publication_keeps_the_newer_inventory() {
        let folder = tempfile::tempdir().unwrap();
        let world = crate::entity::ai::test_support::world(&folder);
        let chunk = ChunkData::empty_sync(0, 0);
        let pos = BlockPos::new(1, 64, 1);
        let key = pos.chunk_position();
        world.level.loaded_chunks.insert(key, chunk.clone());
        let mut tile = Attachment::read(&Block::CLAY, pos, &NbtCompound::new());
        tile.slots = Slots::new(1, None, i64::MAX - 1);
        let tile = Arc::new(tile);
        let slots = tile.slots.as_ref().unwrap();
        let entity: Arc<dyn BlockEntity> = tile.clone();
        world
            .block_entities
            .entry(key)
            .or_default()
            .insert(pos, entity.clone());

        slots.set_stack(0, ItemStack::new(3, &Item::BRICK));
        let mut earlier = NbtCompound::new();
        tile.write_internal(&mut earlier);
        assert_eq!(slots.remove_stack(0).item_count, 3);
        let mut later = NbtCompound::new();
        tile.write_internal(&mut later);
        assert_eq!(earlier.get_long("revision"), later.get_long("revision"));
        assert_ne!(
            earlier.get_long("inventory_revision"),
            later.get_long("inventory_revision")
        );
        assert!(world.store_block_entity_nbt(pos, earlier.clone(), Some(&entity)));
        assert!(world.store_block_entity_nbt(pos, later.clone(), Some(&entity)));
        assert!(world.store_block_entity_nbt(pos, earlier, Some(&entity)));
        let pending = chunk.pending_block_entities.lock().unwrap();
        let saved = pending.get(&pos).unwrap();
        let loaded = Slots::new(1, Some(saved), 1).unwrap();
        assert!(loaded.get_stack(0).is_empty());
        assert_eq!(saved, &later);
    }

    #[tokio::test]
    async fn late_creation_preserves_a_replacement_at_the_same_position() {
        let folder = tempfile::tempdir().unwrap();
        let world = crate::entity::ai::test_support::world(&folder);
        let chunk = ChunkData::empty_sync(0, 0);
        let pos = BlockPos::new(1, 64, 1);
        let key = pos.chunk_position();
        world.level.loaded_chunks.insert(key, chunk.clone());
        chunk.set_block_absolute_y(1, 64, 1, Block::CLAY.default_state.id);
        let delayed = stored(pos, 1);
        let replacement = stored(pos, 1);
        replacement
            .slots
            .as_ref()
            .unwrap()
            .set_stack(0, ItemStack::new(11, &Item::BRICK));
        let current: Arc<dyn BlockEntity> = replacement.clone();
        world.add_block_entity(current.clone());
        world.add_block_entity(delayed);
        let live = world.get_live_block_entity(&pos).unwrap();
        assert!(Arc::ptr_eq(&current, &live));
        let pending = chunk.pending_block_entities.lock().unwrap();
        let saved = pending.get(&pos).unwrap();
        assert_eq!(
            Slots::new(1, Some(saved), 1)
                .unwrap()
                .get_stack(0)
                .item_count,
            11
        );
    }

    #[tokio::test]
    async fn listing_keeps_pending_and_live_entities_in_the_same_chunk_instance() {
        let folder = tempfile::tempdir().unwrap();
        let world = crate::entity::ai::test_support::world(&folder);
        let old = ChunkData::empty_sync(0, 0);
        let active = ChunkData::empty_sync(0, 0);
        let pending_pos = BlockPos::new(1, 64, 3);
        let live_pos = BlockPos::new(2, 64, 3);
        let key = pending_pos.chunk_position();
        let pending = |chunk: &ChunkData, pos, id: &str| {
            let mut tag = NbtCompound::new();
            tag.put_string("id", id.to_owned());
            chunk
                .pending_block_entities
                .lock()
                .unwrap()
                .insert(pos, tag);
        };
        pending(&old, pending_pos, "first:absent");
        pending(&active, pending_pos, "second:stored");
        pending(&active, live_pos, "second:old");
        world.level.loaded_chunks.insert(key, active.clone());
        let live = stored(live_pos, 1);
        world
            .block_entities
            .entry(key)
            .or_default()
            .insert(live_pos, live);
        assert_eq!(entries(&world, &old).count(), 0);
        let names = entries(&world, &active).collect::<HashMap<_, _>>();
        assert_eq!(names.len(), 2);
        assert_eq!(names[&pending_pos], "second:stored");
        assert_eq!(names[&live_pos], "minecraft:clay");
        world.level.loaded_chunks.remove(&key);
        assert_eq!(entries(&world, &active).count(), 0);
    }

    #[tokio::test]
    async fn command_load_advances_local_revisions_without_replacing_the_inventory() {
        let folder = tempfile::tempdir().unwrap();
        let world = crate::entity::ai::test_support::world(&folder);
        let chunk = ChunkData::empty_sync(0, 0);
        let pos = BlockPos::new(1, 64, 1);
        world
            .level
            .loaded_chunks
            .insert(pos.chunk_position(), chunk.clone());
        chunk.set_block_absolute_y(1, 64, 1, Block::CLAY.default_state.id);
        let tile = stored(pos, 1);
        let live: Arc<dyn BlockEntity> = tile.clone();
        place(&world, live.clone());
        let mut before = NbtCompound::new();
        live.write_internal(&mut before);
        let mut imported = NbtCompound::new();
        let other = stored(BlockPos::new(6, 65, 1), 1);
        other
            .slots
            .as_ref()
            .unwrap()
            .set_stack(0, ItemStack::new(23, &Item::APPLE));
        other.write_nbt(&mut imported);
        imported.put_long("revision", 500);
        imported.put_long("inventory_revision", 900);
        assert_eq!(world.load_block_entity_nbt(pos, &imported), Some(true));
        let mut after = NbtCompound::new();
        live.write_internal(&mut after);
        assert!(Arc::ptr_eq(
            &world.get_live_block_entity(&pos).unwrap(),
            &live
        ));
        for key in ["revision", "inventory_revision"] {
            assert_eq!(
                after.get_long(key),
                before.get_long(key).map(|v| v.wrapping_add(1))
            );
        }
        assert_eq!(world.load_block_entity_nbt(pos, &before), None);
        assert_eq!(world.load_block_entity_nbt(pos, &after), Some(false));
        let slots = tile.slots.as_ref().unwrap();
        assert_eq!(slots.get_stack(0).item_count, 23);
        slots.remove_stack_specific(0, 1);
        assert_eq!(world.load_block_entity_nbt(pos, &after), None);
        assert_eq!(slots.get_stack(0).item_count, 22);
        assert_eq!(
            world.load_block_entity_nbt(pos, &NbtCompound::new()),
            Some(true)
        );
        assert!(slots.is_empty());
    }

    #[tokio::test]
    async fn old_chunk_handles_do_not_edit_detached_terrain() {
        let folder = tempfile::tempdir().unwrap();
        let world = crate::entity::ai::test_support::world(&folder);
        let old = ChunkData::empty_sync(0, 0);
        let current = ChunkData::empty_sync(0, 0);
        let pos = BlockPos::new(1, 64, 1);
        let key = pos.chunk_position();
        let prior = old.section.get_block_absolute_y(1, 64, 1);
        world.level.loaded_chunks.insert(key, current.clone());
        let state = Block::CLAY.default_state.id;
        assert!(write_chunk(&world, &old, pos, state).is_err());
        assert!(
            world
                .set_block_in_loaded_chunk(&old, &pos, state, BlockFlags::empty())
                .is_none()
        );
        assert_eq!(old.section.get_block_absolute_y(1, 64, 1), prior);
        assert_eq!(current.section.get_block_absolute_y(1, 64, 1), prior);
        write_chunk(&world, &current, pos, state).unwrap();
        write_chunk(&world, &current, pos, state).unwrap();
        assert_eq!(current.section.get_block_absolute_y(1, 64, 1), Some(state));
        world.level.loaded_chunks.remove(&key);
        assert!(write_chunk(&world, &current, pos, BlockStateId::AIR).is_err());
        assert_eq!(current.section.get_block_absolute_y(1, 64, 1), Some(state));
    }

    #[test]
    fn unwatched_attachments_keep_writes_until_terrain_unload() {
        let pos = BlockPos::new(1, 2, 3);
        let other = BlockPos::new(2, 2, 3);
        let tile = stored(pos, 1);
        let slots = tile.slots.as_ref().unwrap();
        let mut live = ChunkEntities::default();
        live.insert(pos, tile.clone());
        assert!(live.for_unwatch().is_empty());
        live.insert(other, Arc::new(HopperBlockEntity::new(other)));
        let batch = live.for_unwatch();
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].get_position(), other);
        let mut old = NbtCompound::new();
        tile.write_nbt(&mut old);
        slots.set_stack(0, ItemStack::new(13, &Item::BRICK));
        live.remove(&other);
        let batch = live.values().cloned().collect::<Vec<_>>();
        crate::twinstar::live::close_inventories(&batch);
        assert!(tile.has_unsaved_changes(&old));
        assert!(slots.remove_stack(0).is_empty());
        slots.set_stack(0, ItemStack::new(7, &Item::DIAMOND));
        let mut saved = NbtCompound::new();
        tile.write_nbt(&mut saved);
        let restored = Slots::new(1, Some(&saved), 0).unwrap();
        let stack = restored.get_stack(0);
        assert_eq!(stack.item, &Item::BRICK);
        assert_eq!(stack.item_count, 13);
    }

    #[test]
    fn idle_attachments_do_not_enter_the_tick_snapshot() {
        let mut live = ChunkEntities::default();
        for i in 0..1024 {
            let pos = BlockPos::new(i & 15, i >> 8, (i >> 4) & 15);
            live.insert(pos, stored(pos, 0));
        }
        let mut out = Vec::new();
        live.collect_changes(&mut out);
        assert_eq!(out.capacity(), 0);
        let pos = BlockPos::new(1, 1, 1);
        let chest: Arc<dyn BlockEntity> = Arc::new(HopperBlockEntity::new(pos));
        assert!(live.insert(pos, chest.clone()).is_some());
        assert_eq!(live.len(), 1024);
        assert_eq!(live.iter().count(), 1024);
        live.collect_changes(&mut out);
        assert_eq!(out.len(), 1);
        assert!(Arc::ptr_eq(&out[0], &chest));
        let inventory = stored(pos, 9);
        let slots = inventory.slots.as_ref().unwrap();
        slots.mark_dirty();
        assert!(Arc::ptr_eq(
            &live.insert(pos, inventory.clone()).unwrap(),
            &chest
        ));
        out.clear();
        live.collect_changes(&mut out);
        assert_eq!(out.len(), 1);
        assert!(out[0].is_comparator_dirty());
        out.clear();
        slots.mark_dirty();
        live.remove(&pos);
        live.insert(pos, stored(pos, 9));
        live.collect_changes(&mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn replaced_inventories_cannot_crowd_out_live_changes() {
        let mut live = ChunkEntities::default();
        let pos = BlockPos::new(2, 3, 4);
        for _ in 0..2048 {
            let tile = stored(pos, 1);
            tile.slots.as_ref().unwrap().mark_dirty();
            live.insert(pos, tile);
        }
        let other = BlockPos::new(3, 3, 4);
        let tile = stored(other, 1);
        live.insert(other, tile.clone());
        tile.slots.as_ref().unwrap().mark_dirty();
        let mut out = Vec::new();
        live.collect_changes(&mut out);
        assert_eq!(out.len(), 2);
        out.clear();
        live.collect_changes(&mut out);
        assert!(out.is_empty());
        tile.slots.as_ref().unwrap().mark_dirty();
        live.collect_changes(&mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].get_position(), other);
    }

    #[test]
    fn concurrent_inventory_updates_are_coalesced_and_can_rearm() {
        let mut live = ChunkEntities::default();
        let pos = BlockPos::new(2, 3, 4);
        let tile = stored(pos, 16);
        live.insert(pos, tile.clone());
        let slots = tile.slots.as_ref().unwrap();
        std::thread::scope(|scope| {
            for i in 0..8 {
                scope.spawn(move || {
                    for n in 1..=16 {
                        slots.set_stack(i, ItemStack::new(n, &Item::DIAMOND));
                    }
                });
            }
        });
        let mut out = Vec::new();
        live.collect_changes(&mut out);
        assert_eq!(out.len(), 1);
        for i in 0..8 {
            assert_eq!(slots.get_stack(i).item_count, 16);
        }
        out.clear();
        live.collect_changes(&mut out);
        assert!(out.is_empty());
        tile.clear_comparator_dirty();
        tile.clear_dirty();
        slots.remove_stack(1);
        live.collect_changes(&mut out);
        assert_eq!(out.len(), 1);
        assert!(out[0].is_dirty() && out[0].is_comparator_dirty());
    }
}
