//! Dedicated host lifecycle for immutable extensions.
use crate::{
    plugin::{PluginMetadata, cache::calculate_hash_for_bytes},
    server::{Server, ticker::Ticker},
};
use pumpkin_command::{snbt::SnbtParser, string_reader::StringReader};
use pumpkin_config::PumpkinConfig;
use pumpkin_data::{
    Block, BlockId, entity::EntityType, extra_blocks, extra_entities, extra_items, item::Item,
};
use pumpkin_world::world_info::anvil::{LEVEL_DAT_BACKUP_FILE_NAME, LEVEL_DAT_FILE_NAME};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock, atomic::AtomicBool},
};

#[path = "twinstar_block_entity.rs"]
pub mod attachment;
#[path = "twinstar_inventory.rs"]
pub mod inventory;
#[path = "twinstar_live.rs"]
pub mod live;
#[path = "twinstar_entity.rs"]
pub mod replica;
#[path = "twinstar_ticks.rs"]
pub mod ticks;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
const PLATFORM: &str = "twinstar";
const MARKER: &str = "twinstar.json";
static PLAN: OnceLock<Plan> = OnceLock::new();

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Dependency {
    id: String,
    wire: u16,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Module {
    #[serde(skip_serializing)]
    format: u8,
    id: String,
    wire: u16,
    #[serde(skip_serializing)]
    storage: u16,
    #[serde(skip_serializing)]
    requires: Vec<Dependency>,
    items: Vec<Definition>,
    #[serde(
        default,
        deserialize_with = "named_definitions",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    blocks: BTreeMap<String, extra_blocks::Spec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    entities: Vec<extra_entities::Spec>,
    #[serde(default, deserialize_with = "named_definitions", skip_serializing)]
    menus: BTreeMap<String, u16>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Definition {
    key: String,
    stack: u8,
    #[serde(default, skip_serializing)]
    components: BTreeMap<String, String>,
    #[serde(default, skip_serializing)]
    craft_remainder: Option<String>,
    #[serde(
        default,
        deserialize_with = "block_spec",
        skip_serializing_if = "Option::is_none"
    )]
    block: Option<extra_blocks::Spec>,
}

fn named_definitions<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    de: D,
) -> std::result::Result<BTreeMap<String, T>, D::Error> {
    struct Entries<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for Entries<T> {
        type Value = BTreeMap<String, T>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("definitions keyed by name")
        }
        fn visit_map<M: serde::de::MapAccess<'de>>(
            self,
            mut map: M,
        ) -> std::result::Result<Self::Value, M::Error> {
            let mut entries = BTreeMap::new();
            while let Some((key, spec)) = map.next_entry()? {
                if entries.insert(key, spec).is_some() {
                    return Err(serde::de::Error::custom("duplicate definition"));
                }
            }
            Ok(entries)
        }
    }
    de.deserialize_map(Entries(std::marker::PhantomData))
}

fn block_spec<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> std::result::Result<Option<extra_blocks::Spec>, D::Error> {
    extra_blocks::Spec::deserialize(de).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Package {
    version: String,
    sha256: String,
    module: Module,
}

#[derive(Serialize, Deserialize, Default, PartialEq)]
#[serde(deny_unknown_fields)]
struct BlockBinding {
    properties: Vec<extra_blocks::Axis>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    entity: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    standalone: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    slots: Option<u16>,
}

#[derive(Serialize, Deserialize, PartialEq)]
enum EntityBinding {
    #[serde(rename = "mob")]
    Mob,
    #[serde(untagged)]
    Living(bool),
}

#[test]
fn entity_profiles_preserve_existing_ledgers() {
    for tag in ["true", "false", r#""mob""#] {
        let base: EntityBinding = serde_json::from_str(tag).unwrap();
        assert_eq!(serde_json::to_string(&base).unwrap(), tag);
    }
    assert!(serde_json::from_str::<EntityBinding>(r#""other""#).is_err());
}

#[derive(Serialize, Deserialize, Default, PartialEq)]
#[serde(deny_unknown_fields)]
struct Ledger {
    format: u8,
    schemas: BTreeMap<String, u16>,
    items: BTreeMap<String, u8>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    components: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    blocks: BTreeMap<String, BlockBinding>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    entities: BTreeMap<String, EntityBinding>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    previous: Option<String>,
    ledger: Ledger,
    digest: String,
}

impl Record {
    fn read(path: &Path, format: u8) -> Result<Self> {
        let record: Self = serde_json::from_slice(&fs::read(path)?)
            .map_err(|e| format!("invalid TwinStar ledger {}: {e}", path.display()))?;
        if record.ledger.format != format
            || record.ledger.digest(&record.previous)? != record.digest
        {
            return Err("incompatible or damaged TwinStar ledger".into());
        }
        Ok(record)
    }
}

struct Change {
    pending: PathBuf,
    path: PathBuf,
    digest: String,
    resume: bool,
    previous: Option<String>,
}

impl Ledger {
    fn digest(&self, previous: &Option<String>) -> Result<String> {
        Ok(calculate_hash_for_bytes(&serde_json::to_vec(&(
            previous, self,
        ))?))
    }

    fn check(&self, path: &Path) -> Result<Option<Change>> {
        let world = path.parent().ok_or("missing world path")?;
        let pending = path.with_extension("json.pending");
        let resume = pending.try_exists()?;
        let previous = if path.try_exists()? {
            let old = Record::read(path, self.format)?;
            for (id, storage) in &old.ledger.schemas {
                if self.schemas.get(id) != Some(storage) {
                    return Err(format!("world requires {id} storage {storage}").into());
                }
            }
            for (key, binding) in &old.ledger.entities {
                if self.entities.get(key) != Some(binding) {
                    return Err(format!("world requires unchanged entity base for {key}").into());
                }
            }
            for (key, binding) in &old.ledger.blocks {
                if self.blocks.get(key) != Some(binding) {
                    return Err(format!(
                        "world requires unchanged block binding and states for {key}"
                    )
                    .into());
                }
            }
            for (key, stack) in &old.ledger.items {
                if !old.ledger.blocks.contains_key(key)
                    && self.blocks.get(key).is_some_and(|b| !b.standalone)
                {
                    return Err(format!(
                        "world requires unchanged block binding and states for {key}"
                    )
                    .into());
                }
                if self.components.get(key) != old.ledger.components.get(key) {
                    return Err(
                        format!("world requires unchanged item components for {key}").into(),
                    );
                }
                if self.items.get(key) != Some(stack) {
                    return Err(format!("world requires item {key} stack {stack}").into());
                }
            }
            if !world.join(LEVEL_DAT_FILE_NAME).is_file() {
                return Err("level.dat is missing".into());
            }
            if old.ledger == *self && !resume {
                return Ok(None);
            }
            Some(old.digest)
        } else {
            if !resume && world.try_exists()? {
                for child in fs::read_dir(world)? {
                    let child = child?;
                    if child.file_name() != ".twinstar.lock"
                        && !(child.file_name() == "datapacks" && child.file_type()?.is_dir())
                    {
                        return Err("existing world has no TwinStar ledger".into());
                    }
                }
            }
            None
        };
        let digest = self.digest(&previous)?;
        if resume && Record::read(&pending, self.format)?.digest != digest {
            return Err(
                "incomplete registry change: retry the same schema or restore a backup".into(),
            );
        }
        Ok(Some(Change {
            pending,
            path: path.to_owned(),
            digest,
            resume,
            previous,
        }))
    }

    fn begin(&self, path: &Path) -> Result<Option<Change>> {
        let change = self.check(path)?;
        if let Some(step) = &change
            && !step.resume
        {
            let record = serde_json::json!({
                "ledger": self, "previous": step.previous, "digest": step.digest
            });
            let mut file = File::create_new(&step.pending)?;
            file.write_all(&serde_json::to_vec_pretty(&record)?)?;
            file.sync_all()?;
        }
        Ok(change)
    }

    fn publish(&self, step: &Change) -> Result<()> {
        if !self
            .check(&step.path)?
            .is_some_and(|v| v.resume && v.digest == step.digest)
        {
            return Err("registry changed during startup".into());
        }
        fs::rename(&step.pending, &step.path)?;
        Ok(())
    }
}

#[repr(C)]
pub(crate) struct Plan {
    pub(crate) lookup: fn(&str) -> Option<&'static Item>,
    pub(crate) lookup_id: fn(u16) -> Option<&'static Item>,
    pub(crate) scanning: AtomicBool,
    menus: BTreeMap<String, RegisteredMenu>,
    uses: BTreeMap<String, OnceLock<UseInbox>>,
    startup: arc_swap::ArcSwapOption<Startup>,
    _lock: File,
}

struct Startup {
    packages: BTreeMap<String, Package>,
    ledger: Ledger,
    block_registry: String,
    entity_registry: Option<String>,
    menu_registry: Option<String>,
    update: Option<Change>,
}

pub(crate) fn plan() -> Option<&'static Plan> {
    PLAN.get()
}

type CompletedUse = (
    uuid::Uuid,
    i32,
    pumpkin_util::Hand,
    pumpkin_data::item_stack::ItemStack,
);

struct UseInbox {
    records: crossbeam::queue::ArrayQueue<Box<CompletedUse>>,
    missed: std::sync::atomic::AtomicU32,
}

impl UseInbox {
    fn new(capacity: usize) -> Self {
        Self {
            records: crossbeam::queue::ArrayQueue::new(capacity),
            missed: std::sync::atomic::AtomicU32::new(0),
        }
    }

    fn push(&self, record: CompletedUse) {
        if self.records.force_push(Box::new(record)).is_some() {
            self.missed
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    fn drain<T>(
        &self,
        limit: u32,
        mut map: impl FnMut(CompletedUse) -> Option<T>,
    ) -> (u32, Vec<T>) {
        let mut missed = self.missed.swap(0, std::sync::atomic::Ordering::Relaxed);
        let mut out = Vec::new();
        for _ in 0..limit.min(256) {
            let Some(next) = self.records.pop() else {
                break;
            };
            if let Some(value) = map(*next) {
                out.push(value);
            } else {
                missed = missed.saturating_add(1);
            }
        }
        (missed, out)
    }
}

pub(crate) fn record_completed_use(
    player: &crate::entity::player::Player,
    hand: pumpkin_util::Hand,
    item: &pumpkin_data::item_stack::ItemStack,
) {
    if let Some((name, _)) = item.item.registry_key.split_once(':')
        && let Some(queue) = plan()
            .and_then(|p| p.uses.get(name))
            .and_then(OnceLock::get)
    {
        queue.push((
            player.gameprofile.id,
            player.living_entity.entity.entity_id,
            hand,
            item.clone(),
        ));
    }
}

pub fn take_completed_uses<T>(
    name: &str,
    maximum: u32,
    mut map: impl FnMut(
        uuid::Uuid,
        i32,
        pumpkin_util::Hand,
        pumpkin_data::item_stack::ItemStack,
    ) -> Option<T>,
) -> (u32, Vec<T>) {
    let Some(slot) = plan().and_then(|p| p.uses.get(name)) else {
        return (0, Vec::new());
    };
    slot.get_or_init(|| UseInbox::new(1024))
        .drain(maximum, |(id, session, hand, item)| {
            map(id, session, hand, item)
        })
}

#[test]
fn completed_uses_stay_ordered_and_count_overflow_and_departures() {
    use pumpkin_data::item_stack::ItemStack;
    let inbox = UseInbox::new(3);
    for i in 0..4 {
        inbox.push((
            uuid::Uuid::nil(),
            i,
            pumpkin_util::Hand::Right,
            ItemStack::EMPTY.clone(),
        ));
    }
    assert_eq!(inbox.drain(1, |x| Some(x.1)), (1, vec![1]));
    assert_eq!(inbox.drain(8, |x| (x.1 != 2).then_some(x.1)), (1, vec![3]));
    assert_eq!(inbox.drain(1, |x| Some(x.1)), (0, vec![]));
}

fn filename(id: &str) -> String {
    let prefix = if id == PLATFORM { "" } else { "ts_" };
    format!("{prefix}{id}.{}", env::consts::DLL_EXTENSION)
}

fn valid_id(id: &str) -> bool {
    (2..=56).contains(&id.len())
        && id.as_bytes()[0].is_ascii_lowercase()
        && !matches!(
            id,
            "twinstar" | "minecraft" | "pumpkin" | "fabric" | "fabricloader" | "java"
        )
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}

fn valid_key(id: &str, key: &str) -> bool {
    key.len() <= 160
        && key.split_once(':').is_some_and(|(ns, name)| {
            ns == id
                && name.split('/').all(|segment| {
                    !matches!(segment, "" | "." | "..")
                        && segment.bytes().all(|b| {
                            b.is_ascii_lowercase()
                                || b.is_ascii_digit()
                                || matches!(b, b'_' | b'-' | b'.')
                        })
                })
        })
}

impl Plan {
    pub(crate) fn requires_host_tables(&self) -> bool {
        self.startup.load().as_ref().is_none_or(|s| {
            !s.ledger.blocks.is_empty() || s.entity_registry.is_some() || s.menu_registry.is_some()
        })
    }

    pub(crate) fn accepts(&self, meta: &PluginMetadata, path: &Path) -> bool {
        self.startup
            .load()
            .as_ref()
            .is_some_and(|s| s.accepts(meta, path))
    }
}

impl Startup {
    fn accepts(&self, meta: &PluginMetadata, path: &Path) -> bool {
        let id = meta.name.as_str();
        let filename_matches = path.file_name().is_some_and(|n| n == filename(id).as_str());
        let has_platform = meta.dependencies.iter().any(|dep| dep == PLATFORM);
        if id == PLATFORM {
            return filename_matches && meta.dependencies.is_empty();
        }
        if let Some(p) = self.packages.get(id) {
            return filename_matches
                && p.version == meta.version
                && has_platform
                && p.module
                    .requires
                    .iter()
                    .all(|r| meta.dependencies.contains(&r.id));
        }
        !has_platform && !reserved(path)
    }

    fn boot(&self) -> Result<Vec<u8>> {
        use std::fmt::Write as _;
        let base = Item::VANILLA_COUNT;
        let count = usize::from(base) + self.ledger.items.len();
        let mut registry = String::new();
        for n in 0..count {
            let id = u16::try_from(n)?;
            let item = Item::from_id(id).ok_or("incomplete item registry")?;
            let key = item.full_key();
            if item.id != id || Item::from_registry_key(&key) != Some(item) {
                return Err(format!("item lookup failed at {id} {key}").into());
            }
            writeln!(registry, "{id} {key}")?;
        }
        for (key, components) in &self.ledger.components {
            for (kind, raw) in components {
                writeln!(registry, "D {key} {kind} {}:{raw}", raw.len())?;
            }
        }
        for key in self.ledger.items.keys() {
            if let Some(target) =
                Item::from_registry_key(key).and_then(|item| item.crafting_remainder)
            {
                writeln!(registry, "R {key} {}", target.full_key())?;
            }
        }
        #[derive(Serialize)]
        struct Boot<'a> {
            base: u16,
            registry: String,
            blocks: &'a str,
            entities: Option<&'a str>,
            menus: Option<&'a str>,
            block_count: u16,
            state_count: u16,
            modules: Vec<&'a Module>,
        }
        let mut msg = vec![b'B'];
        serde_json::to_writer(
            &mut msg,
            &Boot {
                base,
                registry: calculate_hash_for_bytes(registry.as_bytes()),
                blocks: &self.block_registry,
                entities: self.entity_registry.as_deref(),
                menus: self.menu_registry.as_deref(),
                block_count: extra_blocks::block_count(),
                state_count: extra_blocks::state_count(),
                modules: self.packages.values().map(|p| &p.module).collect(),
            },
        )?;
        Ok(msg)
    }
}

#[derive(Default)]
struct RegisteredMenu {
    raw: i32,
    slots: u16,
}

fn menu_registry(menus: &mut BTreeMap<String, RegisteredMenu>) -> Result<Option<String>> {
    use pumpkin_data::screen::WindowType;
    use std::fmt::Write as _;
    if menus.is_empty() {
        return Ok(None);
    }
    let base = WindowType::Stonecutter as i32 + 1;
    let mut data = String::new();
    for (i, (key, menu)) in menus.iter_mut().enumerate() {
        menu.raw = base
            .checked_add(i32::try_from(i)?)
            .ok_or("menu limit exceeded")?;
        writeln!(data, "M {} {key} {}", menu.raw, menu.slots)?;
    }
    Ok(Some(calculate_hash_for_bytes(data.as_bytes())))
}

#[test]
fn menu_identity_covers_actual_order_and_size() {
    let mut menus = BTreeMap::new();
    assert!(menu_registry(&mut menus).unwrap().is_none());
    for (key, slots) in [("alpha:zz", 256), ("alpha:custom/work", 7)] {
        menus.insert(key.to_owned(), RegisteredMenu { raw: 0, slots });
    }
    assert_eq!(
        menu_registry(&mut menus).unwrap(),
        Some(calculate_hash_for_bytes(
            b"M 26 alpha:custom/work 7\nM 27 alpha:zz 256\n"
        ))
    );
    assert_eq!(menus["alpha:zz"].raw, 27);
    assert!(serde_json::from_str::<Module>(r#"{"format":1,"id":"alpha","wire":1,"storage":1,"requires":[],"items":[],"menus":{"alpha:x":2,"alpha:x":3}}"#).is_err());
}

fn entity_registry(specs: &[extra_entities::Spec]) -> Result<Option<String>> {
    use std::fmt::Write as _;
    if specs.is_empty() {
        return Ok(None);
    }
    let mut data = String::new();
    for (i, spec) in specs.iter().enumerate() {
        let id = u16::try_from(EntityType::ALL.len() + i)?;
        let ty = EntityType::from_raw(id).ok_or("missing entity type")?;
        if ty.id != id
            || ty.resource_name != spec.key
            || EntityType::from_name(&spec.key) != Some(ty)
        {
            return Err(format!("entity lookup failed at {id} {}", spec.key).into());
        }
        writeln!(
            data,
            "T {id} {} {} {} {} {} {} {}",
            spec.key,
            ty.width().to_bits(),
            ty.height().to_bits(),
            ty.eye_height.to_bits(),
            if extra_entities::is_mob(ty.id) {
                2
            } else {
                u8::from(!ty.attributes.is_empty())
            },
            ty.client_tracking_range,
            ty.update_interval
        )?;
    }
    Ok(Some(calculate_hash_for_bytes(data.as_bytes())))
}

fn block_registry(specs: &BTreeMap<String, extra_blocks::Spec>) -> Result<String> {
    let mut geometry = BTreeMap::new();
    use std::fmt::Write as _;
    let mut text = String::new();
    let mut values = Vec::new();
    for raw in 0..extra_blocks::block_count() {
        let block = BlockId::registered(raw).ok_or("missing block")?.to_block();
        let key = block.full_key();
        if Block::from_name(&key) != Some(block) {
            return Err(format!("block lookup failed at {raw} {key}").into());
        }
        write!(text, "B {raw} {key} {}", block.default_state.id.as_u16())?;
        if raw >= BlockId::COUNT {
            write!(text, " {}", block.item_id)?;
            if block.has_block_entity() {
                if extra_blocks::entity_block(block.block_entity_type) != Some(block) {
                    return Err(format!("block entity identity mismatch for {key}").into());
                }
                write!(text, " E {}", block.block_entity_type)?;
                let slots = extra_blocks::inventory_size(block.id);
                if slots > 0 {
                    write!(text, " I {slots}")?;
                    if let Some(access) = extra_blocks::inventory_access(block.id) {
                        for (index, rule) in access.restrictions() {
                            write!(text, " A {index} {} {}", rule.insert, rule.extract)?;
                        }
                    }
                }
            }
            let wake = extra_blocks::wake_mask(block.id);
            if wake != 0 {
                write!(text, " W {wake}")?;
            }
        }
        let physical =
            raw >= BlockId::COUNT && specs.get(&key).is_some_and(|s| s.physics.is_some());
        if physical {
            text.push_str(" P");
            for value in [
                block.hardness,
                block.blast_resistance,
                block.slipperiness,
                block.velocity_multiplier,
                block.jump_velocity_multiplier,
            ] {
                write!(text, " {}", value.to_bits())?;
            }
            if block.bounce_restitution != 0.0 || block.fall_distance_reduction != 0.0 {
                write!(
                    text,
                    " F {} {}",
                    block.bounce_restitution.to_bits(),
                    block.fall_distance_reduction.to_bits()
                )?;
            }
            let first = block.default_state;
            if first.replaceable() {
                text.push_str(" X");
            }
            if block.is_waterloggable() {
                text.push_str(" U 2");
            } else if first.is_liquid() {
                text.push_str(" U 1");
            }
            write!(
                text,
                " {} {}",
                u8::from(first.tool_required()),
                u8::from(!first.can_occlude())
            )?;
        }
        text.push('\n');
        for state in block.states {
            write!(text, "S {}", state.id.as_u16())?;
            values.clear();
            values.extend(block.property_pairs(state.id));
            values.sort_unstable();
            for (name, value) in &values {
                write!(text, " {name}={value}")?;
            }
            if physical {
                write!(
                    text,
                    " L {} {} {}",
                    state.luminance, state.opacity, state.side_flags
                )?;
                for ids in [state.collision_shapes, state.outline_shapes] {
                    let digest = geometry
                        .entry((ids.as_ptr(), ids.len()))
                        .or_insert_with(|| {
                            calculate_hash_for_bytes(&extra_blocks::shape_coordinates(ids))
                        });
                    write!(text, " {digest}")?;
                }
                if state.has_random_ticks() {
                    text.push_str(" R");
                }
            }
            text.push('\n');
        }
    }
    Ok(calculate_hash_for_bytes(text.as_bytes()))
}

fn reserved(path: &Path) -> bool {
    let stem = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    stem == PLATFORM || stem.starts_with("ts_")
}

fn dependencies(packages: &BTreeMap<String, Package>) -> Result<()> {
    for (id, package) in packages {
        let mut seen = BTreeSet::new();
        for dep in &package.module.requires {
            if !seen.insert(&dep.id)
                || packages
                    .get(&dep.id)
                    .is_none_or(|p| p.module.wire != dep.wire)
            {
                return Err(format!("{id} requires {} wire {} once", dep.id, dep.wire).into());
            }
        }
    }
    let mut ready = BTreeSet::new();
    while ready.len() < packages.len() {
        let mark = ready.len();
        for (id, package) in packages {
            if package
                .module
                .requires
                .iter()
                .all(|dep| ready.contains(&dep.id))
            {
                ready.insert(id);
            }
        }
        if mark == ready.len() {
            return Err("circular TwinStar dependencies".into());
        }
    }
    Ok(())
}

fn check_file(path: &Path, max: u64) -> Result<()> {
    let metadata = path
        .symlink_metadata()
        .map_err(|err| format!("{}: {err}", path.display()))?;
    if !metadata.is_file() || !(1..=max).contains(&metadata.len()) {
        return Err(format!("invalid extension file {}", path.display()).into());
    }
    Ok(())
}

fn expand_component_defaults(
    id: pumpkin_data::data_component::DataComponent,
    tag: &mut pumpkin_nbt::tag::NbtTag,
) {
    use pumpkin_data::data_component::DataComponent as Data;
    use pumpkin_nbt::tag::NbtTag;
    let NbtTag::Compound(fields) = tag else {
        return;
    };
    match id {
        Data::Food => {
            if fields.get("can_always_eat").is_none() {
                fields.put_bool("can_always_eat", false);
            }
        }
        Data::Consumable => {
            if fields.get("consume_seconds").is_none() {
                fields.put_float("consume_seconds", 1.6);
            }
            if fields.get("animation").is_none() {
                fields.put_string("animation", "eat".to_owned());
            }
            if fields.get("has_consume_particles").is_none() {
                fields.put_bool("has_consume_particles", true);
            }
            if fields.get("on_consume_effects").is_none() {
                fields.put_list("on_consume_effects", Vec::new());
            }
        }
        _ => {}
    }
}

#[test]
fn vanilla_component_defaults_preserve_explicit_fields() {
    use pumpkin_data::data_component_impl::food::{ConsumableImpl, FoodImpl};
    let parse = |kind: &str, raw: &str| {
        compile_components(&Definition {
            key: "test:sample".into(),
            craft_remainder: None,
            stack: 16,
            components: BTreeMap::from([(format!("minecraft:{kind}"), raw.into())]),
            block: None,
        })
    };
    for (raw, ticks, particles) in [
        ("{}", 32, true),
        (
            "{consume_seconds:1.25f,has_consume_particles:0b}",
            25,
            false,
        ),
    ] {
        let values = parse("consumable", raw).unwrap();
        let item = values[0]
            .1
            .as_any()
            .downcast_ref::<ConsumableImpl>()
            .unwrap();
        assert_eq!(item.animation.to_str(), "eat");
        assert_eq!(item.consume_ticks(), ticks);
        assert_eq!(item.consume_particles, particles);
        assert!(item.effects.is_empty());
    }
    for (raw, always) in [
        ("{nutrition:5,saturation:3.2f}", false),
        ("{nutrition:5,saturation:3.2f,can_always_eat:1b}", true),
    ] {
        let values = parse("food", raw).unwrap();
        let food = values[0].1.as_any().downcast_ref::<FoodImpl>().unwrap();
        assert_eq!(
            (food.nutrition, food.saturation, food.can_always_eat),
            (5, 3.2, always)
        );
    }
    for (kind, raw) in [
        ("food", "{nutrition:5}"),
        ("food", "{nutrition:5,saturation:3.2f,extra:1}"),
        ("consumable", "{animation:unexpected}"),
        ("consumable", "{consume_seconds:1}"),
        ("consumable", "{has_consume_particles:wut}"),
        ("consumable", "{on_consume_effects:[{}]}"),
        ("consumable", "0"),
    ] {
        assert!(parse(kind, raw).is_err(), "{raw}");
    }
}

fn compile_components(item: &Definition) -> Result<extra_items::Defaults> {
    use pumpkin_data::{data_component::DataComponent as Data, data_component_impl::read_data};
    let mut defaults = Vec::with_capacity(item.components.len());
    for (name, raw) in &item.components {
        let error = || format!("invalid or unsupported component {name} for {}", item.key);
        let id = Data::try_from_name(name)
            .filter(|id| id.to_name() == name && id.is_persistent())
            .ok_or_else(error)?;
        if matches!(id, Data::ItemName | Data::ItemModel | Data::MaxStackSize)
            || (id == Data::MaxDamage && item.stack != 1)
        {
            return Err(error().into());
        }
        let mut reader = StringReader::new(raw.as_str());
        let mut tag = SnbtParser::parse_for_commands(&mut reader).map_err(|_| error())?;
        if !reader.remaining_part().trim().is_empty()
            || (id == Data::MaxDamage && tag.extract_int().is_none_or(|n| n <= 0))
            || (id == Data::Damage && tag.extract_int().is_none_or(|n| n < 0))
        {
            return Err(error().into());
        }
        expand_component_defaults(id, &mut tag);
        let value = read_data(id, &tag).ok_or_else(error)?;
        if value.get_self_enum() != id || value.write_data() != tag {
            return Err(format!("lossy component {name} for {}", item.key).into());
        }
        defaults.push((id, value));
    }
    Ok(defaults)
}

/// Freeze Java registries before opening or upgrading the dedicated world.
pub fn prepare(config: &PumpkinConfig, converting: bool) -> Result<()> {
    let cfg = &config.advanced.plugins;
    let net = &config.advanced.networking;
    if converting || !cfg.enabled || cfg.hot_reload || net.bedrock.enabled || net.management.enabled
    {
        return Err(
            "require plugins on, hot reload, Bedrock, management and conversion off".into(),
        );
    }
    let plugins = Path::new("plugins");
    let mut ledger = Ledger {
        format: 1,
        ..Ledger::default()
    };
    let mut packages = BTreeMap::new();
    let mut blocks = BTreeMap::new();
    let mut entities = Vec::new();
    let mut menus = BTreeMap::new();
    let mut libraries = BTreeSet::new();
    let enabled = |id: &str| -> bool {
        let entry = cfg.overrides.get(id);
        entry.is_none_or(|o| o.enabled)
            && entry
                .and_then(|o| o.allow_unsigned)
                .unwrap_or(cfg.allow_unsigned)
    };
    check_file(&plugins.join(filename(PLATFORM)), 512 << 20)?;
    if !enabled(PLATFORM) {
        return Err("TwinStar plugin not enabled".into());
    }
    for entry in fs::read_dir(plugins)? {
        let path = entry?.path();
        if !reserved(&path) {
            continue;
        }
        let ext = path.extension().unwrap_or_default().to_string_lossy();
        if ext.eq_ignore_ascii_case(env::consts::DLL_EXTENSION) || ext.eq_ignore_ascii_case("wasm")
        {
            libraries.insert(path);
            continue;
        }
        if !ext.eq_ignore_ascii_case("json") {
            continue;
        }
        check_file(&path, 1 << 20)?;
        let mut p: Package = serde_json::from_slice(&fs::read(&path)?)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let m = &mut p.module;
        let id = &m.id;
        if m.format != 1
            || !valid_id(id)
            || m.wire == 0
            || m.storage == 0
            || !enabled(id)
            || p.version.is_empty()
            || p.version.len() > 64
            || !path
                .file_name()
                .is_some_and(|n| n == format!("ts_{id}.json").as_str())
            || ledger.schemas.insert(id.clone(), m.storage).is_some()
        {
            return Err(format!("invalid, disabled or duplicate module {id}").into());
        }
        let file = plugins.join(filename(id));
        check_file(&file, 512 << 20)?;
        if calculate_hash_for_bytes(&fs::read(&file)?) != p.sha256 {
            return Err(format!("module binary mismatch {id}").into());
        }
        for item in &m.items {
            if !valid_key(id, &item.key)
                || !(1..=64).contains(&item.stack)
                || ledger.items.insert(item.key.clone(), item.stack).is_some()
            {
                return Err(format!("invalid or duplicate item {}", item.key).into());
            }
            if let Some(target) = &item.craft_remainder {
                let (owner, _) = target
                    .split_once(':')
                    .ok_or("missing crafting remainder namespace")?;
                if !valid_key(owner, target)
                    || target == "minecraft:air"
                    || !(owner == "minecraft"
                        || owner == id
                        || m.requires.iter().any(|d| d.id == owner))
                {
                    return Err(
                        format!("invalid crafting remainder {} -> {target}", item.key).into(),
                    );
                }
            }
            if !item.components.is_empty() {
                ledger
                    .components
                    .insert(item.key.clone(), item.components.clone());
            }
        }
        let paired = m.items.iter_mut().filter_map(|item| {
            let key = &item.key;
            item.block.as_mut().map(|spec| (key, spec, false))
        });
        for (key, spec, standalone) in paired.chain(m.blocks.iter_mut().map(|(k, s)| (k, s, true)))
        {
            if !valid_key(id, key) || blocks.contains_key(key) {
                return Err(format!("invalid or duplicate block {key}").into());
            }
            spec.normalize().map_err(|e| format!("{key}: {e}"))?;
            ledger.blocks.insert(
                key.clone(),
                BlockBinding {
                    properties: spec.properties.clone(),
                    entity: spec.entity,
                    standalone,
                    slots: spec.slots,
                },
            );
            let physics = spec.physics.take();
            let slot_access = std::mem::take(&mut spec.slot_access);
            let wake_on = std::mem::take(&mut spec.wake_on);
            blocks.insert(
                key.clone(),
                extra_blocks::Spec {
                    physics,
                    slot_access,
                    wake_on,
                    ..spec.clone()
                },
            );
        }
        for (key, slots) in std::mem::take(&mut m.menus) {
            if !valid_key(id, &key)
                || !(1..=256).contains(&slots)
                || menus
                    .insert(key.clone(), RegisteredMenu { raw: 0, slots })
                    .is_some()
            {
                return Err(format!("invalid or duplicate menu {key}").into());
            }
        }
        for entity in std::mem::take(&mut m.entities) {
            let binding = if entity.mob {
                EntityBinding::Mob
            } else {
                EntityBinding::Living(entity.living)
            };
            if !valid_key(id, &entity.key)
                || ledger
                    .entities
                    .insert(entity.key.clone(), binding)
                    .is_some()
            {
                return Err(format!("invalid or duplicate entity key {}", entity.key).into());
            }
            entities.push(entity);
        }
        packages.insert(id.clone(), p);
    }
    libraries.remove(&plugins.join(filename(PLATFORM)));
    for key in packages.keys() {
        libraries.remove(&plugins.join(filename(key)));
    }
    if let Some(path) = libraries.first() {
        return Err(format!("unpaired plugin {}", path.display()).into());
    }
    dependencies(&packages)?;
    entities.sort_unstable_by(|a, b| a.key.cmp(&b.key));
    let world = config.basic.get_world_path();
    let marker = world.join(MARKER);
    ledger.check(&marker)?;
    if !ledger.blocks.is_empty()
        && !matches!(
            config.advanced.world.chunk,
            pumpkin_config::chunk::ChunkConfig::Pump
        )
    {
        return Err("extension blocks require PUMP chunk storage".into());
    }
    extra_entities::install(&entities)?;
    let mut defaults = BTreeMap::new();
    let mut remainders = BTreeMap::new();
    for item in packages.values().flat_map(|p| &p.module.items) {
        if let Some(target) = &item.craft_remainder {
            if !ledger.items.contains_key(target) && Item::from_registry_key(target).is_none() {
                return Err(format!("unknown crafting remainder {} -> {target}", item.key).into());
            }
            remainders.insert(item.key.clone(), target.clone());
        }
        if !item.components.is_empty() {
            defaults.insert(item.key.clone(), compile_components(item)?);
        }
    }
    let bound = |key: &str| ledger.blocks.get(key).is_some_and(|b| !b.standalone);
    extra_items::register_with_defaults(ledger.items.clone(), bound, defaults, remainders)?;
    extra_blocks::install(&blocks, bound)?;
    let block_registry = block_registry(&blocks)?;
    let entity_registry = entity_registry(&entities)?;
    let menu_registry = menu_registry(&mut menus)?;
    fs::create_dir_all(&world)?;
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(world.join(".twinstar.lock"))?;
    lock.try_lock()
        .map_err(|err| format!("cannot lock world: {err}"))?;
    let update = ledger.begin(&marker)?;
    PLAN.set(Plan {
        lookup: Item::from_registry_key,
        lookup_id: Item::from_id,
        scanning: AtomicBool::new(false),
        uses: packages
            .iter()
            .filter(|(_, p)| !p.module.items.is_empty())
            .map(|(name, _)| (name.clone(), OnceLock::new()))
            .collect(),
        menus,
        startup: arc_swap::ArcSwapOption::from(Some(Arc::new(Startup {
            packages,
            ledger,
            block_registry,
            entity_registry,
            menu_registry,
            update,
        }))),
        _lock: lock,
    })
    .map_err(|_| "duplicate TwinStar start".into())
}

/// Require live, matching instances before the first tick and the first admission.
pub async fn activate(server: &Arc<Server>) -> Result<()> {
    let plan = plan()
        .ok_or("no extension plan")?
        .startup
        .swap(None)
        .ok_or("TwinStar activation already consumed")?;
    let entries = server.plugin_manager.plugin_entries().await;
    for name in std::iter::once(PLATFORM).chain(plan.packages.keys().map(String::as_str)) {
        let mut matches = entries.iter().filter(|entry| entry.name() == name);
        let Some(entry) = matches.next() else {
            return Err(format!("missing active plugin {name}").into());
        };
        if matches.next().is_some()
            || !entry.status.is_active()
            || !entry
                .metadata
                .as_ref()
                .is_some_and(|m| plan.accepts(m, &entry.path))
        {
            return Err(format!("inactive or duplicate plugin {name}: {}", entry.status).into());
        }
    }
    let result = server
        .plugin_manager
        .send_message("pumpkin", PLATFORM, &plan.boot()?)
        .await
        .map_err(|()| "no platform response")??;
    let expected = if plan.menu_registry.is_some() {
        b"ready/3"
    } else {
        b"ready/2"
    };
    if result != expected {
        return Err("incompatible platform".into());
    }
    let root = server.basic_config.get_world_path();
    let level = root.join(LEVEL_DAT_FILE_NAME);
    let existing = level.try_exists()?;
    if existing {
        fs::copy(&level, root.join(LEVEL_DAT_BACKUP_FILE_NAME))?;
    }
    if !existing || server.basic_config.hardcore {
        server.save_world_info()?;
    }
    if let Some(path) = &plan.update {
        plan.ledger.publish(path)?;
    }
    tracing::info!(
        "TWINSTAR_READY modules={} items={} ticks={}",
        plan.packages.len(),
        plan.ledger.items.len(),
        server.tick_count.load(std::sync::atomic::Ordering::Relaxed)
    );
    drop(plan);
    Ticker::spawn(server.clone())?;
    Ok(())
}
