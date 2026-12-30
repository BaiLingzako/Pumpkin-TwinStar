//! Immutable Java block and state tables, installed once before world load.
#[cfg(feature = "item")]
use crate::item::Item;
use crate::{Block, BlockId, BlockState, BlockStateId};
use serde::{Deserialize, Serialize};
#[cfg(feature = "item")]
use std::collections::BTreeMap;
use std::{
    borrow::Cow,
    collections::BTreeSet,
    sync::{
        OnceLock,
        atomic::{AtomicU16, Ordering},
    },
};

#[path = "slot_access.rs"]
mod access;
#[path = "block_physics.rs"]
mod physics;
pub use access::{Permissions, SlotAccess, SlotRule};
pub(crate) use physics::shape;
pub use physics::{FluidMode, Physics};

pub fn shape_coordinates(ids: &[u16]) -> Vec<u8> {
    ids.iter()
        .flat_map(|&id| {
            let b = shape(id);
            [b.min.x, b.min.y, b.min.z, b.max.x, b.max.y, b.max.z].map(|q| (q * 16.0) as u8)
        })
        .collect()
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Spec {
    pub properties: Vec<Axis>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub physics: Option<Physics>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub entity: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slots: Option<u16>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub slot_access: Vec<SlotRule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wake_on: Vec<Wake>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Axis {
    pub name: String,
    pub values: Vec<String>,
    pub default: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
#[repr(u8)]
pub enum Wake {
    Place = 1,
    Neighbor = 2,
    Inventory = 4,
}

impl Spec {
    fn wake_mask(&self) -> Result<u8, &'static str> {
        let mut mask = 0;
        for &trigger in &self.wake_on {
            let bit = trigger as u8;
            if mask & bit != 0 {
                return Err("duplicate block wake trigger");
            }
            if trigger == Wake::Inventory && self.slots.is_none() {
                return Err("inventory wake requires slots");
            }
            mask |= bit;
        }
        Ok(mask)
    }
}

const AVAILABLE: usize = (u16::MAX - BlockStateId::COUNT) as usize;
const _: () = assert!(BlockId::COUNT < BlockStateId::COUNT);

const _: () = assert!(BlockId::GENERATED_OWNERS.len() == BlockStateId::COUNT as usize);

static BY_STATE: OnceLock<Box<[&'static Block]>> = OnceLock::new();

#[inline]
pub(crate) fn by_state(id: BlockStateId) -> &'static Block {
    let index = usize::from(id.as_u16() - BlockStateId::COUNT);
    BY_STATE
        .get()
        .and_then(|table| table.get(index))
        .copied()
        .unwrap_or(&Block::AIR)
}

static OWNERS: [AtomicU16; u16::MAX as usize + 1] = {
    let mut out = [const { AtomicU16::new(BlockId::AIR.as_u16()) }; u16::MAX as usize + 1];
    let mut i = 0;
    while i < BlockId::GENERATED_OWNERS.len() {
        out[i] = AtomicU16::new(BlockId::GENERATED_OWNERS[i].as_u16());
        i += 1;
    }
    out
};

#[inline]
pub(crate) fn owner_id(id: BlockStateId) -> u16 {
    OWNERS[usize::from(id.as_u16())].load(Ordering::Acquire)
}

#[inline]
pub(crate) fn state(id: BlockStateId) -> &'static BlockState {
    let index = usize::from(id.as_u16() - BlockStateId::COUNT);
    TABLES
        .get()
        .and_then(|t| t.states.get(index))
        .unwrap_or(Block::AIR.default_state)
}

fn token(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
}

impl Spec {
    /// Java orders its property names lexicographically. Value order is author-defined.
    pub fn normalize(&mut self) -> Result<usize, &'static str> {
        if self
            .slots
            .is_some_and(|n| !self.entity || !(1..=256).contains(&n))
        {
            return Err("slots requires a block entity and 1..256 slots");
        }
        self.wake_mask()?;
        if !self.slot_access.is_empty() {
            SlotAccess::validate(self.slots.unwrap_or(0), &self.slot_access)?;
        }
        self.properties.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        if self.properties.windows(2).any(|w| w[0].name == w[1].name) {
            return Err("duplicate block property");
        }
        let mut count = 1;
        for axis in &self.properties {
            let n = axis.values.len();
            if n < 2 || n > AVAILABLE / count {
                return Err("invalid block state count");
            }
            if !token(&axis.name)
                || !axis.name.as_bytes()[0].is_ascii_lowercase()
                || !axis.values.iter().all(|v| token(v))
                || !axis.values.contains(&axis.default)
                || axis.values.iter().collect::<BTreeSet<_>>().len() != n
            {
                return Err("invalid block property or default");
            }
            count *= n;
        }
        Ok(count)
    }
}

struct Field {
    axis: Axis,
    stride: usize,
    sorted: Vec<u16>,
}

struct Entry {
    id: BlockId,
    owner: usize,
    name: Cow<'static, str>,
    item: u16,
    loot: String,
    fields: Vec<Field>,
    water: Option<crate::blocks::PropertySlot>,
    range: std::ops::Range<usize>,
    default: usize,
    physical: [f32; 7],
    entity: u16,
    slots: u16,
    access: Option<Box<SlotAccess>>,
    wake: u8,
    block: OnceLock<Block>,
}

struct Tables {
    owners: BTreeMap<String, usize>,
    entries: Box<[Entry]>,
    states: Box<[BlockState]>,
    entities: Box<[usize]>,
    item_base: u16,
    by_item: Box<[u16]>,
}

static TABLES: OnceLock<Tables> = OnceLock::new();

impl Tables {
    fn block(&'static self, entry: &'static Entry) -> &'static Block {
        entry.block.get_or_init(|| {
            let states = &self.states[entry.range.clone()];
            let [
                hardness,
                blast_resistance,
                slipperiness,
                velocity_multiplier,
                jump_velocity_multiplier,
                bounce_restitution,
                fall_distance_reduction,
            ] = entry.physical;
            Block {
                id: entry.id,
                name: &entry.name,
                hardness,
                blast_resistance,
                slipperiness,
                velocity_multiplier,
                jump_velocity_multiplier,
                bounce_restitution,
                fall_distance_reduction,
                item_id: entry.item,
                block_entity_type: entry.entity,
                default_state: &states[entry.default],
                property_slots: entry.water.as_slice(),
                states,
                loot_table: Some(&entry.loot),
                ..Block::CLAY
            }
        })
    }
}

/// Independent blocks use the same empty item binding as vanilla water and fire.
#[cfg(feature = "item")]
pub fn install(
    specs: &BTreeMap<String, Spec>,
    is_bound: impl Fn(&str) -> bool,
) -> Result<(), &'static str> {
    let mut entries = Vec::with_capacity(specs.len());
    let mut total = 0;
    let mut palette = physics::Palette::default();
    let mut states = Vec::new();
    let mut entities = Vec::new();
    let mut by_item = Vec::new();
    let mut owners = BTreeMap::new();
    for (key, spec) in specs {
        let (ns, path) = key.split_once(':').ok_or("expected block namespace")?;
        if ns.is_empty()
            || ns == "minecraft"
            || path.is_empty()
            || path.contains(':')
            || Block::from_name(key).is_some()
        {
            return Err("invalid or duplicate block");
        }
        let (name, item) = if is_bound(key) {
            let item = Item::from_registry_key(key).ok_or("missing block item")?;
            let offset = item
                .id
                .checked_sub(Item::VANILLA_COUNT)
                .ok_or("vanilla block item")? as usize;
            if item.registry_key != key || offset < by_item.len() {
                return Err("invalid block item order");
            }
            by_item.resize(offset, u16::MAX);
            by_item.push(entries.len() as u16);
            (Cow::Borrowed(item.registry_key), item.id)
        } else {
            (Cow::Owned(key.clone()), Item::AIR.id)
        };
        let mut spec = spec.clone();
        let count = spec.normalize()?;
        let wake = spec.wake_mask()?;
        let start = total;
        if count > AVAILABLE - start {
            return Err("block state table overflow");
        }
        let physics = spec.physics.unwrap_or_default();
        let (compiled, water) = physics.compile(&spec.properties, count, &mut palette)?;
        states.extend(compiled);
        let physical = [
            physics.hardness,
            physics.resistance,
            physics.friction,
            physics.speed,
            physics.jump,
            physics.bounce_restitution,
            physics.fall_distance_reduction,
        ];
        let mut fields = Vec::with_capacity(spec.properties.len());
        let mut stride = count;
        let mut default = 0;
        for axis in spec.properties {
            stride /= axis.values.len();
            let mut sorted: Vec<_> = (0..axis.values.len() as u16).collect();
            sorted.sort_unstable_by_key(|&i| axis.values[usize::from(i)].as_str());
            default += stride
                * axis
                    .values
                    .iter()
                    .position(|v| v == &axis.default)
                    .ok_or("missing default")?;
            fields.push(Field {
                axis,
                stride,
                sorted,
            });
        }
        let id = BlockId::extension(entries.len());
        let entity = if spec.entity {
            let number = crate::block_properties::BLOCK_ENTITY_TYPES.len() + entities.len();
            if number >= usize::from(u16::MAX) {
                return Err("too many block entity types");
            }
            entities.push(entries.len());
            number as u16
        } else {
            u16::MAX
        };
        total += count;
        let next = owners.len();
        let owner = *owners.entry(ns.to_owned()).or_insert(next);
        entries.push(Entry {
            id,
            owner,
            name,
            item,
            loot: format!("{ns}:blocks/{path}"),
            fields,
            water,
            range: start..total,
            default,
            physical,
            entity,
            slots: spec.slots.unwrap_or(0),
            access: SlotAccess::compile(spec.slots.unwrap_or(0), &spec.slot_access)?,
            wake,
            block: OnceLock::new(),
        });
    }
    let mut installed = false;
    let tables = TABLES.get_or_init(|| {
        installed = true;
        let mut states = palette.finish(states);
        for entry in entries.iter().filter(|e| e.slots > 0) {
            for state in &mut states[entry.range.clone()] {
                state.state_flags |= crate::block_state::HAS_ANALOG_OUTPUT_SIGNAL;
            }
        }
        Tables {
            owners,
            entries: entries.into_boxed_slice(),
            states,
            entities: entities.into_boxed_slice(),
            item_base: Item::VANILLA_COUNT,
            by_item: by_item.into_boxed_slice(),
        }
    });
    if !installed {
        return Err("block table already installed");
    }
    let mut index = Vec::with_capacity(total);
    for entry in &tables.entries {
        index.resize(entry.range.end, tables.block(entry));
    }
    BY_STATE
        .set(index.into_boxed_slice())
        .map_err(|_| "state table already installed")?;
    for entry in &tables.entries {
        for index in entry.range.clone() {
            OWNERS[BlockStateId::COUNT as usize + index]
                .store(entry.id.as_u16(), Ordering::Release);
        }
    }
    for entry in &tables.entries {
        let block = tables.block(entry);
        if (entry.item != Item::AIR.id && Block::from_item_id(entry.item) != Some(block))
            || Block::from_name(&entry.name) != Some(block)
        {
            return Err("block identity mismatch");
        }
        for state in block.states {
            if Block::from_state_id(state.id) != block
                || BlockState::from_id(state.id) != state
                || state.outline_shapes.is_empty()
                || state.opacity > 15
                || state.luminance > 15
            {
                return Err("invalid block state descriptor");
            }
        }
    }
    Ok(())
}

fn entry(id: BlockId) -> Option<&'static Entry> {
    let index = id.as_u16().checked_sub(BlockId::COUNT)?;
    TABLES.get()?.entries.get(usize::from(index))
}

pub(crate) fn block(offset: u16) -> Option<&'static Block> {
    let tables = TABLES.get()?;
    Some(tables.block(tables.entries.get(usize::from(offset))?))
}

pub(crate) fn by_key(key: &str) -> Option<&'static Block> {
    let tables = TABLES.get()?;
    let i = tables
        .entries
        .binary_search_by_key(&key, |e| e.name.as_ref())
        .ok()?;
    Some(tables.block(&tables.entries[i]))
}

pub fn owner_index(id: BlockId) -> Option<usize> {
    Some(entry(id)?.owner)
}

pub fn author_index(namespace: &str) -> Option<usize> {
    TABLES.get()?.owners.get(namespace).copied()
}

pub fn author_count() -> usize {
    TABLES.get().map_or(0, |tables| tables.owners.len())
}

pub fn wake_mask(id: BlockId) -> u8 {
    entry(id).map_or(0, |e| e.wake)
}

pub fn inventory_access(id: BlockId) -> Option<&'static SlotAccess> {
    entry(id)?.access.as_deref()
}

pub fn inventory_size(id: BlockId) -> u16 {
    entry(id).map_or(0, |e| e.slots)
}

pub fn entity_block(number: u16) -> Option<&'static Block> {
    let offset =
        usize::from(number).checked_sub(crate::block_properties::BLOCK_ENTITY_TYPES.len())?;
    let tables = TABLES.get()?;
    Some(tables.block(&tables.entries[*tables.entities.get(offset)?]))
}

pub fn entity_type_id(key: &str) -> Option<u16> {
    if let Some(block) = entity_key(key) {
        return Some(block.block_entity_type);
    }
    let bare = key.strip_prefix("minecraft:").unwrap_or(key);
    crate::block_properties::BLOCK_ENTITY_TYPES
        .iter()
        .position(|&name| name == bare)
        .and_then(|index| u16::try_from(index).ok())
}

pub fn entity_type_key(id: u16) -> Option<String> {
    if let Some(name) = crate::block_properties::BLOCK_ENTITY_TYPES.get(usize::from(id)) {
        return Some(format!("minecraft:{name}"));
    }
    Some(entity_block(id)?.name.to_owned())
}

pub fn entity_key(name: &str) -> Option<&'static Block> {
    if name.starts_with("minecraft:") || !name.contains(':') {
        return None;
    }
    by_key(name).filter(|block| block.has_block_entity())
}

pub(crate) fn by_item(item: u16) -> Option<&'static Block> {
    #[cfg(feature = "item")]
    if item < Item::VANILLA_COUNT {
        return None;
    }
    let tables = TABLES.get()?;
    let offset = usize::from(item.checked_sub(tables.item_base)?);
    let i = usize::from(*tables.by_item.get(offset)?);
    Some(tables.block(tables.entries.get(i)?))
}

#[must_use]
pub fn block_count() -> u16 {
    BlockId::COUNT + TABLES.get().map_or(0, |t| t.entries.len() as u16)
}

#[must_use]
pub fn state_count() -> u16 {
    BlockStateId::COUNT + TABLES.get().map_or(0, |t| t.states.len() as u16)
}

pub fn properties(
    id: BlockStateId,
) -> Option<impl ExactSizeIterator<Item = (&'static str, &'static str)>> {
    let raw = id.as_u16().checked_sub(BlockStateId::COUNT)?;
    let e = entry(id.to_block_id())?;
    let offset = usize::from(raw) - e.range.start;
    Some(e.fields.iter().map(move |field| {
        let i = offset / field.stride % field.axis.values.len();
        (field.axis.name.as_str(), field.axis.values[i].as_str())
    }))
}

pub fn transform(
    state: BlockStateId,
    rotation: crate::Rotation,
    mirror: crate::Mirror,
) -> BlockStateId {
    use crate::Property;
    if rotation == crate::Rotation::None && mirror == crate::Mirror::None {
        return state;
    }
    let Some(fields) = properties(state) else {
        return state;
    };
    let axes: Vec<_> = fields
        .filter(|(name, _)| matches!(*name, "facing" | "axis" | "orientation" | "rotation"))
        .filter_map(|(key, value)| Property::from_str_pair(key, value))
        .collect();
    if axes.is_empty() {
        return state;
    }
    let rotated = crate::transform_block_properties("", &axes, rotation, mirror);
    resolve_from(
        state,
        rotated.iter().map(|p| (p.key_str(), p.value_str())),
        false,
    )
    .unwrap_or(state)
}

/// Partial lookups inherit unspecified defaults. Stored palettes require all properties.
pub fn resolve<'a>(
    block: &Block,
    properties: impl IntoIterator<Item = (&'a str, &'a str)>,
    complete: bool,
) -> Option<BlockStateId> {
    resolve_from(block.default_state.id, properties, complete)
}

pub fn resolve_from<'a>(
    state: BlockStateId,
    properties: impl IntoIterator<Item = (&'a str, &'a str)>,
    complete: bool,
) -> Option<BlockStateId> {
    let block = state.to_block();
    let e = entry(block.id)?;
    let mut offset = usize::from(state.as_u16() - block.states[0].id.as_u16());
    let mut seen = 0u32;
    for (name, value) in properties {
        let i = e
            .fields
            .binary_search_by(|a| a.axis.name.as_str().cmp(name))
            .ok()?;
        if seen & (1 << i) != 0 {
            return None;
        }
        seen |= 1 << i;
        let Field {
            axis,
            stride,
            sorted,
        } = &e.fields[i];
        let slot = sorted
            .binary_search_by(|&j| axis.values[usize::from(j)].as_str().cmp(value))
            .ok()?;
        let new = usize::from(sorted[slot]);
        let old = (offset / stride) % axis.values.len();
        offset = offset - old * stride + new * stride;
    }
    if complete && seen.count_ones() as usize != e.fields.len() {
        return None;
    }
    block.states.get(offset).map(|s| s.id)
}

#[cfg(all(test, feature = "item"))]
pub(crate) fn verify_installation() {
    let spec: Spec = serde_json::from_str(
        r#"{"properties":[
        {"name":"tone","values":["red","yellow","blue"],"default":"yellow"},
        {"name":"frame","values":["on","off"],"default":"off"}
    ],"entity":true,"physics":{"hardness":2.5,"resistance":4,"requires_tool":true,
    "bounce_restitution":0.5,"fall_distance_reduction":0.875,
    "random_ticks":true,"variants":[{"when":{"frame":"on"},"light":12},
    {"when":{"tone":"blue"},"random_ticks":false},
    {"when":{"tone":"blue"},"collision":[[0,0,0,16,8,16]]}]}}"#,
    )
    .unwrap();
    let specs = BTreeMap::from([
        ("aa:gear".to_owned(), spec),
        (
            "mm:surface".to_owned(),
            Spec {
                properties: vec![],
                physics: None,
                entity: true,
                slots: Some(27),
                slot_access: vec![],
                wake_on: vec![Wake::Inventory, Wake::Place],
            },
        ),
        (
            "zz:gear".to_owned(),
            Spec {
                properties: vec![],
                physics: None,
                entity: false,
                slots: None,
                slot_access: vec![],
                wake_on: vec![],
            },
        ),
        (
            "zz:reed".to_owned(),
            serde_json::from_str(r#"{"properties":[],"physics":{"fluid":"water","replaceable":true,"transparent":true}}"#).unwrap(),
        ),
        (
            "zz:wicker".to_owned(),
            serde_json::from_str(r#"{"properties":[
                {"name":"waterlogged","values":["true","false"],"default":"false"},
                {"name":"width","values":["one","two","three"],"default":"two"}
            ],"physics":{"fluid":"waterlogged","transparent":true}}"#).unwrap(),
        ),
    ]);
    let is_bound = |key: &str| key.ends_with(":gear");
    install(&specs, is_bound).unwrap();
    assert!(install(&specs, is_bound).is_err());
    let a = Block::from_name("aa:gear").unwrap();
    let z = Block::from_name("zz:gear").unwrap();
    assert_eq!(Block::from_name("minecraft:aa:gear"), None);
    assert_eq!(Block::from_name("gear"), None);
    assert_eq!(a.id.as_u16(), BlockId::COUNT);
    let surface = Block::from_name("mm:surface").unwrap();
    assert_eq!(surface.id.as_u16(), BlockId::COUNT + 1);
    assert_eq!(surface.item_id, Item::AIR.id);
    assert_eq!(Block::from_item_id(surface.item_id), Some(&Block::AIR));
    assert_eq!(Item::from_registry_key("mm:surface"), None);
    assert_eq!(entity_key("mm:surface"), Some(surface));
    assert_eq!(author_count(), 3);
    assert_eq!(author_index("mm"), owner_index(surface.id));
    assert_ne!(author_index("aa"), owner_index(z.id));
    assert_eq!(author_index("missing"), None);
    assert_eq!(owner_index(Block::BARREL.id), None);
    assert_eq!(inventory_size(surface.id), 27);
    assert_eq!(wake_mask(surface.id), 5);
    assert_eq!(wake_mask(a.id), 0);
    assert_eq!(wake_mask(Block::BARREL.id), 0);
    assert!(surface.default_state.has_analog_output_signal());
    assert!(!a.default_state.has_analog_output_signal());
    assert_eq!(inventory_size(a.id), 0);
    assert_eq!(inventory_size(Block::BARREL.id), 0);
    assert_eq!(z.id.as_u16(), BlockId::COUNT + 2);
    assert_eq!(a.states.len(), 6);
    assert_eq!(a.bounce_restitution, 0.5);
    assert_eq!(a.fall_distance_reduction, 0.875);
    assert_eq!(z.bounce_restitution, 0.0);
    assert_eq!(z.fall_distance_reduction, 0.0);
    assert!(a.has_block_entity() && !z.has_block_entity());
    assert_eq!(entity_key("aa:gear"), Some(a));
    assert_eq!(entity_block(a.block_entity_type), Some(a));
    assert_eq!(entity_type_id("aa:gear"), Some(a.block_entity_type));
    assert_eq!(
        entity_type_key(a.block_entity_type).as_deref(),
        Some("aa:gear")
    );
    assert_eq!(entity_type_id("minecraft:aa:gear"), None);
    assert_eq!(entity_type_id("zz:gear"), None);
    assert_eq!(entity_type_key(u16::MAX), None);
    for (i, name) in crate::block_properties::BLOCK_ENTITY_TYPES
        .iter()
        .enumerate()
    {
        let full = format!("minecraft:{name}");
        assert_eq!(entity_type_id(&full), Some(i as u16));
        assert_eq!(entity_type_key(i as u16), Some(full));
    }
    assert_eq!(entity_key("zz:gear"), None);
    assert_eq!(entity_block(u16::MAX), None);
    assert_eq!(a.hardness, 2.5);
    assert_eq!(a.blast_resistance, 4.0);
    assert!(a.states[0].tool_required());
    for (i, state) in a.states.iter().enumerate() {
        assert_eq!(state.has_random_ticks(), i % 3 != 2);
        assert_eq!(
            crate::block_properties::has_random_ticks(state.id),
            state.has_random_ticks()
        );
    }
    assert!(!crate::block_properties::has_random_ticks(
        z.default_state.id
    ));
    assert_eq!(a.states[2].id.to_state().luminance, 12);
    assert_eq!(a.states[5].id.to_state().luminance, 0);
    let half = a.states[2].id.to_state();
    assert!(!half.is_full_cube());
    assert!(half.is_side_solid(crate::BlockDirection::Down));
    assert!(!half.is_side_solid(crate::BlockDirection::Up));
    assert_eq!(half.get_block_collision_shapes().next().unwrap().max.y, 0.5);
    assert_eq!(half.get_block_outline_shapes().next().unwrap().max.y, 0.5);
    assert_eq!(
        z.default_state.state_flags,
        Block::CLAY.default_state.state_flags
    );
    assert_eq!(
        z.default_state.side_flags,
        Block::CLAY.default_state.side_flags
    );
    assert_eq!(a.default_state.id, a.states[4].id);
    assert_eq!(surface.default_state.id.as_u16(), BlockStateId::COUNT + 6);
    assert_eq!(z.default_state.id.as_u16(), BlockStateId::COUNT + 7);
    assert_eq!(block_count(), BlockId::COUNT + 5);
    assert_eq!(state_count(), BlockStateId::COUNT + 15);
    assert_eq!(BY_STATE.get().unwrap().len(), 15);
    for (index, &owner) in BlockId::GENERATED_OWNERS.iter().enumerate() {
        let id = BlockStateId::new(index as u16).unwrap();
        assert_eq!(id.to_block_id(), owner);
        assert_eq!(id.to_block().id, owner);
    }
    for (index, &block) in BY_STATE.get().unwrap().iter().enumerate() {
        let id = BlockStateId::registered(BlockStateId::COUNT + index as u16).unwrap();
        assert_eq!(id.to_block_id(), block.id);
        assert!(std::ptr::eq(id.to_block(), block));
    }
    let reed = Block::from_name("zz:reed").unwrap();
    let wicker = Block::from_name("zz:wicker").unwrap();
    assert!(reed.default_state.replaceable());
    assert!(reed.default_state.is_liquid() && !reed.is_waterloggable());
    #[cfg(feature = "data_component")]
    {
        let lookup = <Block as crate::data_component_impl::IDSetContent>::from_id;
        assert_eq!(lookup(Block::CLAY.id.as_u16()), Some(&Block::CLAY));
        assert_eq!(lookup(wicker.id.as_u16()), Some(wicker));
        assert!(lookup(block_count()).is_none());
    }
    assert!(wicker.is_waterloggable() && !wicker.default_state.is_liquid());
    assert_eq!(wicker.default_state.id, wicker.states[4].id);
    for i in 0..3 {
        let dry = wicker.states[i + 3].id;
        let wet = wicker.set_waterlogged(dry, true).unwrap();
        assert_eq!(wet, wicker.states[i].id);
        for id in [dry, wet] {
            let pairs = wicker.property_pairs(id).collect::<Vec<_>>();
            assert_eq!(pairs.len(), 2);
            assert_eq!(resolve(wicker, pairs, true), Some(id));
        }
        assert_eq!(wicker.set_waterlogged(wet, false), Some(dry));
        assert_eq!(wicker.set_waterlogged(wet, true), None);
        assert_eq!(
            resolve_from(wet, [("width", "two")], false),
            Some(wicker.states[1].id)
        );
        assert!(wet.is_waterlogged() && crate::block_properties::is_liquid(wet));
        assert_eq!(wet.to_state().opacity, 1);
        assert_eq!(dry.to_state().opacity, 0);
        #[cfg(feature = "fluid")]
        {
            use crate::fluid::Fluid;
            assert_eq!(Fluid::of_block_state(dry).id, Fluid::EMPTY.id);
            let (fluid, state) = Fluid::fluid_state_of(wet);
            assert_eq!(fluid.id, Fluid::WATER.id);
            assert!(state.is_source);
        }
    }
    assert!(BlockId::registered(block_count()).is_none());
    assert!(BlockStateId::registered(state_count()).is_none());
    assert_eq!(Block::from_item_id(a.item_id), Some(a));
    assert_eq!(Block::from_item_id(z.item_id), Some(z));
    assert_eq!(Block::from_item_id(z.item_id + 1), None);
    for b in [a, surface, z, reed, wicker] {
        for s in b.states {
            assert_eq!(BlockStateId::registered(s.id.as_u16()), Some(s.id));
            assert_eq!(s.id.to_block(), b);
            assert_eq!(s.id.to_block_id(), b.id);
            let pairs = properties(s.id).unwrap().collect::<Vec<_>>();
            assert_eq!(resolve(b, pairs.iter().rev().copied(), true), Some(s.id));
        }
    }
    assert_eq!(
        properties(a.states[2].id).unwrap().collect::<Vec<_>>(),
        vec![("frame", "on"), ("tone", "blue")]
    );
    assert_eq!(resolve(a, [("tone", "blue")], false), Some(a.states[5].id));
    assert_eq!(resolve(a, [("tone", "blue")], true), None);
    assert_eq!(resolve(a, [("tone", "red"), ("tone", "blue")], true), None);
    assert_eq!(resolve(a, [("speed", "red")], false), None);
    assert_eq!(resolve(a, [("tone", "one")], false), None);
    assert_eq!(
        resolve(a, [("tone", "blue"), ("frame", "on")], true),
        Some(a.states[2].id)
    );
    for raw in 0..BlockStateId::COUNT {
        let id = BlockStateId::new(raw).unwrap();
        assert_eq!(id.to_state().id, id);
        assert_eq!(BlockStateId::registered(raw), Some(id));
        assert_eq!(
            id.to_block_id(),
            BlockId::GENERATED_OWNERS[usize::from(raw)]
        );
        assert_eq!(id.to_block().id, id.to_block_id());
        assert!(properties(id).is_none());
    }
}

#[cfg(test)]
#[test]
fn reject_bad_axes_and_products() {
    let axis = Axis {
        name: "shape".into(),
        values: vec!["zz".into(), "aa".into()],
        default: "zz".into(),
    };
    let mut test = Spec {
        properties: vec![axis.clone()],
        physics: None,
        entity: false,
        slots: Some(1),
        slot_access: vec![],
        wake_on: vec![],
    };
    assert!(test.normalize().is_err());
    test.entity = true;
    test.wake_on = vec![Wake::Neighbor, Wake::Neighbor];
    assert!(test.normalize().is_err());
    test.slots = None;
    test.wake_on = vec![Wake::Inventory];
    assert!(test.normalize().is_err());
    test.wake_on.clear();
    for size in [0, 257] {
        test.slots = Some(size);
        assert!(test.normalize().is_err());
    }
    test.slots = Some(256);
    assert_eq!(test.normalize().unwrap(), 2);
    test.properties.push(axis.clone());
    assert!(test.normalize().is_err());
    test.properties.pop();
    test.properties[0].default = "none".into();
    assert!(test.normalize().is_err());
    test.properties[0] = axis.clone();
    test.properties[0].values[1] = "zz".into();
    assert!(test.normalize().is_err());
    test.properties = (0..16)
        .map(|n| Axis {
            name: format!("x_{n}"),
            ..axis.clone()
        })
        .collect();
    assert!(test.normalize().is_err());
    let mut bad = axis;
    bad.name = "bad key".into();
    test.properties = vec![bad];
    assert!(test.normalize().is_err());
}
