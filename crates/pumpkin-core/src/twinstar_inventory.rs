use crate::{
    block::entities::{BlockEntity, hopper::HopperBlockEntity},
    entity::player::Player,
    world::World,
};
use pumpkin_data::screen::WindowType;
use pumpkin_data::{
    BlockDirection,
    data_component_impl::BundleContentsImpl,
    extra_blocks::{Permissions, SlotAccess},
    item_stack::ItemStack,
};
use pumpkin_inventory::{
    Clearable, Inventory, split_stack_slice, sync_read_items_from_nbt, sync_write_items_to_nbt,
};
use pumpkin_inventory::{
    player::player_inventory::PlayerInventory,
    screen_handler::{
        InventoryPlayer, ScreenHandler, ScreenHandlerBehaviour, ScreenHandlerFactory,
        SharedScreenHandler,
    },
    slot::{NormalSlot, Slot},
};
use pumpkin_nbt::{NbtCompound, tag::NbtTag};
use pumpkin_protocol::java::server::play::SlotActionType;
use pumpkin_util::{math::position::BlockPos, text::TextComponent};
use std::{
    any::Any,
    sync::{
        Arc, Mutex, RwLock, RwLockReadGuard,
        atomic::{AtomicBool, Ordering},
    },
};

struct Contents {
    items: Box<[ItemStack]>,
    version: i64,
    detached: bool,
}

pub(crate) struct Slots {
    size: usize,
    access: Option<&'static SlotAccess>,
    contents: RwLock<Contents>,
    operation: Mutex<()>,
    pub(super) signal: super::live::Signal,
    dirty: AtomicBool,
    comparator: AtomicBool,
}

const VERSION: &str = "inventory_revision";

impl Slots {
    #[cfg(test)]
    pub(crate) fn new(size: u16, tag: Option<&NbtCompound>, revision: i64) -> Option<Arc<Self>> {
        Self::with_access(size, tag, revision, None)
    }

    pub(crate) fn with_access(
        size: u16,
        tag: Option<&NbtCompound>,
        revision: i64,
        access: Option<&'static SlotAccess>,
    ) -> Option<Arc<Self>> {
        let size = usize::from(size);
        if !(1..=256).contains(&size) {
            return None;
        }
        let mut items = vec![ItemStack::EMPTY.clone(); size].into_boxed_slice();
        if let Some(saved) = tag {
            sync_read_items_from_nbt(saved, &mut items);
        }
        Some(Arc::new(Self {
            size,
            access,
            operation: Mutex::new(()),
            signal: super::live::Signal::default(),
            contents: RwLock::new(Contents {
                items,
                version: tag.and_then(|t| t.get_long(VERSION)).unwrap_or(revision),
                detached: false,
            }),
            dirty: AtomicBool::new(false),
            comparator: AtomicBool::new(false),
        }))
    }

    fn read(&self) -> RwLockReadGuard<'_, Contents> {
        self.contents
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn edit(&self) -> std::sync::MutexGuard<'_, ()> {
        self.operation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn detach(&self) {
        let _edit = self.edit();
        self.contents
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .detached = true;
    }

    pub(crate) fn take_on_replacement(&self) -> Box<[ItemStack]> {
        let _edit = self.edit();
        let mut store = self
            .contents
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if store.detached {
            return Box::default();
        }
        store.detached = true;
        std::mem::take(&mut store.items)
    }

    pub(crate) fn snapshot<T>(&self, nbt: &mut NbtCompound, state: impl FnOnce() -> T) -> T {
        let edit = self.edit();
        let store = self.read();
        drop(edit);
        let current = state();
        nbt.put_long(VERSION, store.version);
        sync_write_items_to_nbt(&store.items, nbt);
        if nbt.get("Items").is_none() {
            nbt.put_list("Items", Vec::new());
        }
        current
    }

    pub(super) fn saved_after(saved: &NbtCompound, candidate: &NbtCompound) -> bool {
        saved
            .get_long(VERSION)
            .zip(candidate.get_long(VERSION))
            .is_some_and(|(a, b)| a.wrapping_sub(b) > 0)
    }

    pub(crate) fn unsaved(&self, saved: &NbtCompound) -> bool {
        self.dirty() || saved.get_long(VERSION) != Some(self.read().version)
    }

    fn decode(&self, entries: &[NbtTag]) -> Result<Box<[ItemStack]>, String> {
        if entries.len() > self.size {
            return Err("too many inventory entries".into());
        }
        let mut items = vec![ItemStack::EMPTY.clone(); self.size].into_boxed_slice();
        for entry in entries {
            let tag = entry
                .extract_compound()
                .ok_or("expected inventory compound")?;
            let slot = usize::from(tag.get_byte("Slot").ok_or("expected byte Slot")? as u8);
            let cell = items.get_mut(slot).ok_or("slot outside inventory")?;
            if !cell.is_empty() {
                return Err("duplicate inventory slot".into());
            }
            if tag.get("count").is_some() && tag.get_numeric_int("count").is_none()
                || tag.get("components").is_some() && tag.get_compound("components").is_none()
            {
                return Err("malformed inventory stack".into());
            }
            let stack = ItemStack::read_item_stack(tag).ok_or("invalid inventory stack")?;
            if stack.is_empty() || stack.item_count > stack.get_max_stack_size() {
                return Err("empty or oversized inventory stack".into());
            }
            *cell = stack;
        }
        Ok(items)
    }

    pub(super) fn prepare_import(&self, tag: &mut NbtCompound, same_position: bool) {
        if !same_position || tag.get(VERSION).is_none() {
            tag.put_long(VERSION, self.read().version);
        }
        if tag.get("Items").is_none() {
            tag.put_list("Items", Vec::new());
        }
    }

    pub(super) fn prepare_write(
        &self,
        tag: &NbtCompound,
    ) -> Result<Option<Box<[ItemStack]>>, String> {
        match tag.get("Items") {
            None => Ok(None),
            Some(NbtTag::List(entries)) => self.decode(entries).map(Some),
            Some(_) => Err("expected Items list".into()),
        }
    }

    #[cfg(test)]
    fn apply(&self, tag: &NbtCompound, commit: impl FnOnce(bool) -> bool) -> Result<bool, String> {
        self.apply_prepared(tag, &mut self.prepare_write(tag)?, commit)
    }

    pub(super) fn apply_prepared(
        &self,
        tag: &NbtCompound,
        desired: &mut Option<Box<[ItemStack]>>,
        commit: impl FnOnce(bool) -> bool,
    ) -> Result<bool, String> {
        let _edit = self.operation.try_lock().map_err(|_| "inventory busy")?;
        let mut store = self.contents.try_write().map_err(|_| "inventory busy")?;
        if store.detached {
            return Err("detached inventory".into());
        }
        if (desired.is_some() || tag.get(VERSION).is_some())
            && tag.get_long(VERSION) != Some(store.version)
        {
            return Err("missing or stale inventory revision".into());
        }
        let mut changed = false;
        if let Some(items) = desired.as_mut()
            && !items
                .iter()
                .zip(store.items.iter())
                .all(|(a, b)| a.are_equal(b))
        {
            std::mem::swap(&mut store.items, items);
            self.modified(&mut store);
            changed = true;
        }
        Ok(commit(changed))
    }

    fn modified(&self, store: &mut Contents) {
        store.version = store.version.wrapping_add(1);
        self.mark_dirty();
    }

    fn mutate<T>(&self, slot: usize, f: impl FnOnce(&mut ItemStack) -> (T, bool)) -> Option<T> {
        let mut store = self
            .contents
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if store.detached {
            return None;
        }
        let (result, changed) = f(store.items.get_mut(slot)?);
        if changed {
            self.modified(&mut store);
        }
        Some(result)
    }

    fn take(&self, slot: usize) -> ItemStack {
        self.mutate(slot, |item| {
            let old = std::mem::replace(item, ItemStack::EMPTY.clone());
            let changed = !old.is_empty();
            (old, changed)
        })
        .unwrap_or(ItemStack::EMPTY.clone())
    }

    fn take_part(&self, slot: usize, amount: u8) -> ItemStack {
        self.mutate(slot, |item| {
            let part = split_stack_slice(std::slice::from_mut(item), 0, amount);
            let changed = !part.is_empty();
            (part, changed)
        })
        .unwrap_or(ItemStack::EMPTY.clone())
    }

    fn put(&self, slot: usize, stack: ItemStack) {
        self.mutate(slot, |item| {
            let changed = !item.are_equal(&stack);
            if changed {
                *item = stack;
            }
            ((), changed)
        });
    }

    fn select_bundle(&self, slot: usize, selected: i32) -> bool {
        if let Some(p) = self.access.and_then(|a| a.permissions(slot))
            && !(p.player_extract() && p.player_insert())
        {
            return false;
        }
        let Ok(_edit) = self.operation.try_lock() else {
            return false;
        };
        self.mutate(slot, |stack| {
            if stack
                .get_data_component::<BundleContentsImpl>()
                .is_none_or(|b| {
                    b.get_selected_item_index() == -1 && b.index_is_outside_allowed_bounds(selected)
                })
            {
                return (false, false);
            }
            // Bundle selection is transient and excluded from the serialized stack.
            (toggle_bundle(stack, selected), false)
        })
        .unwrap_or(false)
    }

    fn clear_items(&self) {
        let mut store = self
            .contents
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !store.detached && store.items.iter().any(|s| !s.is_empty()) {
            store.items.fill_with(|| ItemStack::EMPTY.clone());
            self.modified(&mut store);
        }
    }

    pub(crate) fn dirty(&self) -> bool {
        self.dirty.load(Ordering::Acquire)
    }

    pub(crate) fn clear_dirty(&self) {
        self.dirty.store(false, Ordering::Release);
    }

    pub(crate) fn recheck_loaded(&self) {
        if !self.is_empty() {
            self.comparator.store(true, Ordering::Release);
        }
    }

    pub(crate) fn comparator_dirty(&self) -> bool {
        self.comparator.load(Ordering::Acquire)
    }

    pub(crate) fn clear_comparator_dirty(&self) {
        self.comparator.store(false, Ordering::Release);
    }
}

impl Inventory for Slots {
    fn can_transfer_to(&self, into: &dyn Inventory, slot: usize, item: &ItemStack) -> bool {
        if slot >= self.size || item.is_empty() {
            return false;
        }
        if self
            .access
            .and_then(|r| r.permissions(slot))
            .is_some_and(|p| !p.automation_extract())
        {
            return false;
        }
        let capacity = item
            .get_max_stack_size()
            .min(into.get_max_count_per_stack());
        let fits = |dst: &ItemStack| {
            dst.is_empty()
                || (dst.item_count < capacity && dst.are_items_and_components_equal(item))
        };
        if let Some(hopper) = into.as_any().downcast_ref::<HopperBlockEntity>() {
            return hopper
                .items
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .any(fits);
        }
        (0..into.size()).any(|i| {
            into.is_valid_slot_for(i, item)
                && (!into.is_sided() || into.can_place_item_through_face(i, item, None))
                && fits(&into.get_stack(i))
        })
    }

    fn is_sided(&self) -> bool {
        self.access.is_some()
    }

    fn get_slots_for_face(&self, face: BlockDirection) -> &'static [usize] {
        self.access.map_or(&[], |rules| rules.slots(face))
    }

    fn can_place_item_through_face(
        &self,
        index: usize,
        _: &ItemStack,
        face: Option<BlockDirection>,
    ) -> bool {
        self.access.map_or(index < self.size, |rules| {
            rules.permissions(index).is_some_and(|p| match face {
                Some(d) => p.insert_from(d),
                None => p == Permissions::OPEN,
            })
        })
    }

    fn can_take_item_through_face(
        &self,
        index: usize,
        _: &ItemStack,
        face: BlockDirection,
    ) -> bool {
        self.access.map_or(index < self.size, |rules| {
            rules
                .permissions(index)
                .is_some_and(|p| p.extract_from(face))
        })
    }

    fn size(&self) -> usize {
        self.size
    }

    fn is_empty(&self) -> bool {
        let store = self.read();
        store.detached || store.items.iter().all(ItemStack::is_empty)
    }

    fn get_stack(&self, slot: usize) -> ItemStack {
        let store = self.read();
        if store.detached {
            return ItemStack::EMPTY.clone();
        }
        store
            .items
            .get(slot)
            .cloned()
            .unwrap_or(ItemStack::EMPTY.clone())
    }

    fn remove_stack(&self, slot: usize) -> ItemStack {
        let _edit = self.edit();
        self.take(slot)
    }

    fn remove_stack_specific(&self, slot: usize, amount: u8) -> ItemStack {
        let _edit = self.edit();
        self.take_part(slot, amount)
    }

    fn set_stack(&self, slot: usize, stack: ItemStack) {
        let _edit = self.edit();
        self.put(slot, stack);
    }

    fn update_stack(&self, slot: usize, update: &mut dyn FnMut(&mut ItemStack) -> bool) -> bool {
        let Ok(_edit) = self.operation.try_lock() else {
            return false;
        };
        self.mutate(slot, |item| {
            let mut next = item.clone();
            let changed = update(&mut next);
            if changed {
                *item = next;
            }
            (changed, changed)
        })
        .unwrap_or(false)
    }

    fn mark_dirty(&self) {
        self.dirty.store(true, Ordering::Release);
        self.comparator.store(true, Ordering::Release);
        self.signal.wake();
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl Clearable for Slots {
    fn clear(&self) {
        let _edit = self.edit();
        self.clear_items();
    }
}

// Shared by the screen's slots while the screen owns the inventory edit.
struct MenuAccess(Arc<Slots>);

impl Inventory for MenuAccess {
    fn size(&self) -> usize {
        self.0.size
    }
    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    fn get_stack(&self, slot: usize) -> ItemStack {
        self.0.get_stack(slot)
    }
    fn remove_stack(&self, slot: usize) -> ItemStack {
        self.0.take(slot)
    }
    fn remove_stack_specific(&self, slot: usize, amount: u8) -> ItemStack {
        self.0.take_part(slot, amount)
    }
    fn set_stack(&self, slot: usize, stack: ItemStack) {
        self.0.put(slot, stack);
    }
    fn mark_dirty(&self) {
        self.0.mark_dirty();
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}
impl Clearable for MenuAccess {
    fn clear(&self) {
        self.0.clear_items();
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Vanilla(WindowType),
    Registered { raw: i32, key: &'static str },
}

impl Kind {
    fn vanilla(self) -> Option<WindowType> {
        match self {
            Self::Vanilla(ty) => Some(ty),
            Self::Registered { .. } => None,
        }
    }
}

struct MenuFactory {
    owner: Arc<dyn BlockEntity>,
    slots: Arc<Slots>,
    kind: Kind,
    title: TextComponent,
}

pub(crate) struct Menu {
    kind: Kind,
    owner: Arc<dyn BlockEntity>,
    slots: Arc<Slots>,
    behaviour: ScreenHandlerBehaviour,
    drops: Mutex<Vec<ItemStack>>,
}

fn window(size: usize, columns: u8) -> Option<WindowType> {
    Some(match (size, columns) {
        (5, 5) => WindowType::Hopper,
        (9, 3) => WindowType::Generic3x3,
        (9, 9) => WindowType::Generic9x1,
        (18, 9) => WindowType::Generic9x2,
        (27, 9) => WindowType::Generic9x3,
        (36, 9) => WindowType::Generic9x4,
        (45, 9) => WindowType::Generic9x5,
        (54, 9) => WindowType::Generic9x6,
        _ => return None,
    })
}

pub fn open(
    world: &Arc<World>,
    pos: BlockPos,
    player: &Player,
    title: TextComponent,
    columns: u8,
) -> Option<u8> {
    open_with(world, pos, player, title, |size| {
        window(size, columns).map(Kind::Vanilla)
    })
}

pub fn open_registered(
    world: &Arc<World>,
    pos: BlockPos,
    player: &Player,
    title: TextComponent,
    caller: &str,
    key: &str,
) -> Option<u8> {
    if !super::valid_key(caller, key) {
        return None;
    }
    let (key, menu) = super::plan()?.menus.get_key_value(key)?;
    open_with(world, pos, player, title, |size| {
        (size == usize::from(menu.slots)).then_some(Kind::Registered { raw: menu.raw, key })
    })
}

pub fn current(world: &Arc<World>, player: &Player) -> Option<(&'static str, BlockPos, u8)> {
    if !Arc::ptr_eq(&player.world(), world) {
        return None;
    }
    let active = player.current_screen_handler.try_lock().ok()?.clone();
    let guard = active.try_lock().ok()?;
    let menu = guard.as_any().downcast_ref::<Menu>()?;
    let Kind::Registered { key, .. } = menu.kind else {
        return None;
    };
    menu.can_use(player)
        .then(|| (key, menu.owner.get_position(), menu.sync_id()))
}

fn open_with(
    world: &Arc<World>,
    pos: BlockPos,
    player: &Player,
    title: TextComponent,
    choose: impl FnOnce(usize) -> Option<Kind>,
) -> Option<u8> {
    if !Arc::ptr_eq(&player.world(), world) || !player.can_interact_with_block_at(&pos, 4.0) {
        return None;
    }
    let owner = world.get_block_entity(&pos)?;
    let slots = owner
        .as_any()
        .downcast_ref::<super::attachment::Attachment>()?
        .slots
        .clone()?;
    let kind = choose(slots.size)?;
    player.open_handled_screen(
        &MenuFactory {
            owner,
            slots,
            kind,
            title,
        },
        Some(pos),
    )
}

struct GuardedSlot {
    inner: NormalSlot,
    permissions: Permissions,
}

impl Slot for GuardedSlot {
    fn get_inventory(&self) -> Arc<dyn Inventory> {
        self.inner.get_inventory()
    }
    fn get_index(&self) -> usize {
        self.inner.get_index()
    }
    fn set_id(&self, index: usize) {
        self.inner.set_id(index);
    }
    fn mark_dirty(&self) {
        self.inner.mark_dirty();
    }
    fn can_insert(&self, _: &ItemStack) -> bool {
        self.permissions.player_insert()
    }
    fn can_take_items(&self, _: &dyn InventoryPlayer) -> bool {
        self.permissions.player_extract()
    }
    fn get_max_item_count_for_stack(&self, stack: &ItemStack) -> u8 {
        if self.permissions.player_insert() {
            self.inner.get_max_item_count_for_stack(stack)
        } else {
            0
        }
    }
}

fn inventory_slot(
    inventory: Arc<dyn Inventory>,
    index: usize,
    access: Option<&SlotAccess>,
) -> Arc<dyn Slot> {
    let inner = NormalSlot::new(inventory, index);
    if let Some(permissions) = access.and_then(|rules| rules.permissions(index))
        && !(permissions.player_insert() && permissions.player_extract())
    {
        Arc::new(GuardedSlot { inner, permissions })
    } else {
        Arc::new(inner)
    }
}

fn toggle_bundle(stack: &mut ItemStack, selected: i32) -> bool {
    let Some(contents) = stack.get_data_component_mut::<BundleContentsImpl>() else {
        return false;
    };
    let before = contents.get_selected_item_index();
    contents.toggle_selected_item(selected);
    contents.get_selected_item_index() != before
}

fn guarded_click(
    behaviour: &ScreenHandlerBehaviour,
    access: &SlotAccess,
    index: i32,
    button: i32,
    mode: &SlotActionType,
) -> bool {
    let Some(p) = access.permissions(index as usize) else {
        return false;
    };
    if p.player_extract() {
        return false;
    }
    if *mode == SlotActionType::Clone {
        return true;
    }
    if !p.player_insert() || *mode != SlotActionType::Pickup || !matches!(button, 0 | 1) {
        return false;
    }
    let slot = &behaviour.slots[index as usize];
    let dest = slot.get_stack();
    if dest.is_empty() {
        return false;
    }
    let mut cursor = behaviour
        .cursor_stack
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !cursor.is_empty() && dest.are_items_and_components_equal(&cursor) {
        let count = if button == 1 { 1 } else { cursor.item_count };
        *cursor = slot.insert_stack_count(cursor.clone(), count);
    }
    true
}

impl ScreenHandlerFactory for MenuFactory {
    fn create_screen_handler(
        &self,
        sync_id: u8,
        inventory: &Arc<PlayerInventory>,
        player: &dyn InventoryPlayer,
    ) -> Option<SharedScreenHandler> {
        let mut menu = Menu {
            kind: self.kind,
            owner: self.owner.clone(),
            slots: self.slots.clone(),
            behaviour: ScreenHandlerBehaviour::new(sync_id, self.kind.vanilla()),
            drops: Mutex::default(),
        };
        if !menu.can_use(player) {
            return None;
        }
        menu.behaviour.container_slots = self.slots.size;
        let access: Arc<dyn Inventory> = Arc::new(MenuAccess(self.slots.clone()));
        for index in 0..self.slots.size {
            menu.add_slot(inventory_slot(access.clone(), index, self.slots.access));
        }
        let player_inventory: Arc<dyn Inventory> = inventory.clone();
        menu.add_player_slots(&player_inventory);
        Some(Arc::new(Mutex::new(menu)))
    }
    fn get_display_name(&self) -> TextComponent {
        self.title.clone()
    }
}

impl Menu {
    pub(crate) fn take_drops(&mut self) -> Vec<ItemStack> {
        std::mem::take(
            self.drops
                .get_mut()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }
}

impl ScreenHandler for Menu {
    fn java_menu_id(&self) -> Option<i32> {
        Some(match self.kind {
            Kind::Vanilla(ty) => ty as i32,
            Kind::Registered { raw, .. } => raw,
        })
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
    fn get_behaviour(&self) -> &ScreenHandlerBehaviour {
        &self.behaviour
    }
    fn get_behaviour_mut(&mut self) -> &mut ScreenHandlerBehaviour {
        &mut self.behaviour
    }

    fn is_slot_valid(&self, index: i32) -> bool {
        matches!(index, -999 | -1) || (0..self.behaviour.slots.len() as i32).contains(&index)
    }

    fn can_use(&self, viewer: &dyn InventoryPlayer) -> bool {
        viewer
            .as_any()
            .downcast_ref::<Player>()
            .is_some_and(|player| self.owner.still_valid_for(player))
    }

    fn set_selected_bundle_item_index(&mut self, index: i32, selected: i32) {
        let Ok(i) = usize::try_from(index) else {
            return;
        };
        if i < self.slots.size {
            if !self.slots.select_bundle(i, selected) {
                self.cancel();
            }
        } else if let Some(slot) = self.behaviour.slots.get(i)
            && let Some(owner) = slot
                .get_inventory()
                .as_any()
                .downcast_ref::<PlayerInventory>()
        {
            let mut items = owner
                .main_inventory
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(stack) = items.get_mut(slot.get_index()) {
                toggle_bundle(stack, selected);
            }
        }
    }

    fn on_slot_click(
        &mut self,
        index: i32,
        button: i32,
        mode: SlotActionType,
        player: &dyn InventoryPlayer,
    ) {
        if !self.can_use(player) || player.is_spectator() || !self.is_slot_valid(index) {
            self.cancel();
            return;
        }
        let slots = self.slots.clone();
        let Ok(edit) = slots.operation.try_lock() else {
            self.cancel();
            return;
        };
        if slots.read().detached {
            drop(edit);
            self.cancel();
            return;
        }
        if let Some(access) = slots.access
            && guarded_click(&self.behaviour, access, index, button, &mode)
        {
            return;
        }
        self.internal_on_slot_click(index, button, mode, player);
    }

    fn drop_from_slot(&self, _player: &dyn InventoryPlayer, stack: ItemStack) {
        self.drops
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(stack);
    }

    fn quick_move(&mut self, player: &dyn InventoryPlayer, index: i32) -> ItemStack {
        let Some(source) = self.behaviour.slots.get(index as usize).cloned() else {
            return ItemStack::EMPTY.clone();
        };
        let mut stack = source.get_stack();
        if stack.is_empty() || !source.can_take_items(player) {
            return ItemStack::EMPTY.clone();
        }
        let original = stack.clone();
        let end = self.slots.size as i32;
        let moved = if index < end {
            self.insert_item(&mut stack, end, self.behaviour.slots.len() as i32, true)
        } else {
            self.insert_item(&mut stack, 0, end, false)
        };
        if !moved {
            return ItemStack::EMPTY.clone();
        }
        source.set_stack(if stack.is_empty() {
            ItemStack::EMPTY.clone()
        } else {
            stack
        });
        original
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pumpkin_data::item::Item;

    fn guarded_inventory() -> Arc<Slots> {
        static POLICY: std::sync::LazyLock<Box<SlotAccess>> = std::sync::LazyLock::new(|| {
            let rules = serde_json::from_str::<Vec<pumpkin_data::extra_blocks::SlotRule>>(
                r#"[
                {"slots":[0],"insert":[],"extract":["down","player"]},
                {"slots":[1],"insert":["up","player"],"extract":["player"]},
                {"slots":[2],"insert":["player","east"],"extract":[]},
                {"slots":[3,4],"insert":[],"extract":[]}
            ]"#,
            )
            .unwrap();
            SlotAccess::compile(5, &rules).unwrap().unwrap()
        });
        Slots::with_access(5, None, 1, Some(&POLICY)).unwrap()
    }

    #[test]
    fn bundle_selection_requires_a_writable_current_stack() {
        let slots = guarded_inventory();
        let mut bag = ItemStack::new(1, &Item::BUNDLE);
        let contents = bag.get_data_component_mut::<BundleContentsImpl>().unwrap();
        assert!(contents.try_insert(&mut ItemStack::new(2, &Item::BRICK)));
        for i in 0..slots.size {
            slots.set_stack(i, bag.clone());
        }
        let revision = slots.read().version;
        slots.clear_dirty();
        slots.clear_comparator_dirty();
        for i in [0, 2, 3, 4] {
            assert!(!slots.select_bundle(i, 0));
        }
        let lock = slots.edit();
        assert!(!slots.select_bundle(1, 0));
        assert_eq!(slots.read().version, revision);
        drop(lock);
        assert!(slots.select_bundle(1, 0));
        assert_eq!(slots.read().version, revision);
        assert!(!slots.dirty() && !slots.comparator_dirty());
        let removed = slots.remove_stack(1);
        assert_ne!(slots.read().version, revision);
        let contents = removed.get_data_component::<BundleContentsImpl>().unwrap();
        assert_eq!(contents.get_selected_item_index(), 0);
        assert!(!slots.select_bundle(1, -1));
        assert!(slots.get_stack(1).is_empty());
        slots.set_stack(1, bag);
        slots.detach();
        assert!(!slots.select_bundle(1, 0));
    }

    #[test]
    fn blocked_hopper_keeps_version_and_comparator_stable() {
        let source = guarded_inventory();
        source.set_stack(0, ItemStack::new(2, &Item::BRICK));
        let into = HopperBlockEntity::new(BlockPos::new(0, 0, 0));
        for index in 0..into.size() {
            into.set_stack(index, ItemStack::new(1, &Item::DIAMOND));
        }
        source.clear_dirty();
        source.clear_comparator_dirty();
        let before = source.read().version;
        for _ in 0..20 {
            assert!(matches!(
                HopperBlockEntity::try_take_from_source(&into, &*source),
                Ok(false)
            ));
        }
        assert_eq!(source.read().version, before);
        assert!(!source.dirty() && !source.comparator_dirty());
        into.set_stack(2, ItemStack::new(63, &Item::BRICK));
        assert!(matches!(
            HopperBlockEntity::try_take_from_source(&into, &*source),
            Ok(true)
        ));
        assert_eq!(source.read().version, before.wrapping_add(1));
        assert!(source.dirty() && source.comparator_dirty());
        assert_eq!(into.get_stack(2).item_count, 64);
        assert_eq!(source.get_stack(0).item_count, 1);
        assert!(matches!(
            HopperBlockEntity::try_take_from_source(&into, &*source),
            Ok(false)
        ));
    }

    #[test]
    fn sided_insert_skips_existing_output_and_hidden_slots() {
        let slots = guarded_inventory();
        slots.set_stack(0, ItemStack::new(7, &Item::BRICK));
        let add = |direction| {
            HopperBlockEntity::add_item(None, &*slots, ItemStack::new(2, &Item::BRICK), direction)
        };
        assert!(slots.is_sided());
        assert!(add(Some(BlockDirection::Up)).is_empty());
        assert!(add(Some(BlockDirection::East)).is_empty());
        assert_eq!(add(Some(BlockDirection::Down)).item_count, 2);
        assert_eq!(add(Some(BlockDirection::North)).item_count, 2);
        assert_eq!(add(None).item_count, 2);
        assert_eq!(slots.get_stack(0).item_count, 7);
        assert_eq!(slots.get_stack(1).item_count, 2);
        assert_eq!(slots.get_stack(2).item_count, 2);
        assert!(slots.get_stack(3).is_empty() && slots.get_stack(4).is_empty());
        assert!(slots.can_take_item_through_face(0, &slots.get_stack(0), BlockDirection::Down));
        assert!(!slots.can_take_item_through_face(2, &slots.get_stack(2), BlockDirection::East));
        let open = Slots::new(5, None, 1).unwrap();
        assert!(!open.is_sided());
        assert!(
            HopperBlockEntity::add_item(
                None,
                &*open,
                ItemStack::new(2, &Item::BRICK),
                Some(BlockDirection::Up)
            )
            .is_empty()
        );
    }

    #[test]
    fn menu_rejects_merges_and_can_top_up_a_deposit_slot() {
        let slots = guarded_inventory();
        let access = slots.access.unwrap();
        let inventory: Arc<dyn Inventory> = Arc::new(MenuAccess(slots.clone()));
        let mut view = ScreenHandlerBehaviour::new(1, Some(WindowType::Hopper));
        for i in 0..slots.size {
            view.slots
                .push(inventory_slot(inventory.clone(), i, slots.access));
        }
        let brick = ItemStack::new(2, &Item::BRICK);
        assert!(!view.slots[0].can_insert(&brick));
        assert_eq!(view.slots[0].get_max_item_count_for_stack(&brick), 0);
        assert!(!view.slots[3].can_insert(&brick));
        assert!(guarded_click(&view, access, 3, 0, &SlotActionType::Clone));
        slots.set_stack(2, brick.clone());
        *view.cursor_stack.lock().unwrap() = brick;
        assert!(guarded_click(&view, access, 2, 1, &SlotActionType::Pickup));
        assert_eq!(slots.get_stack(2).item_count, 3);
        assert_eq!(view.cursor_stack.lock().unwrap().item_count, 1);
        assert!(guarded_click(&view, access, 2, 0, &SlotActionType::Pickup));
        assert_eq!(slots.get_stack(2).item_count, 4);
        assert!(view.cursor_stack.lock().unwrap().is_empty());
        *view.cursor_stack.lock().unwrap() = ItemStack::new(2, &Item::SUGAR);
        assert!(guarded_click(&view, access, 2, 0, &SlotActionType::Pickup));
        assert_eq!(slots.get_stack(2).item_count, 4);
        assert_eq!(view.cursor_stack.lock().unwrap().item_count, 2);
    }

    fn snapshot(slots: &Slots) -> NbtCompound {
        let mut tag = NbtCompound::new();
        slots.snapshot(&mut tag, || ());
        tag
    }

    #[test]
    fn item_round_trip_and_hopper_revision() {
        let slots = Slots::new(256, None, 17).unwrap();
        slots.set_stack(255, ItemStack::new(12, &Item::DIAMOND));
        let saved = snapshot(&slots);
        let reloaded = Slots::new(256, Some(&saved), 0).unwrap();
        assert_eq!(snapshot(&reloaded), saved);
        let approved = reloaded.get_stack(255);
        let one = HopperBlockEntity::take_one(&*reloaded, 255, &approved).unwrap();
        assert_eq!(one.item_count, 1);
        assert_eq!(reloaded.get_stack(255).item_count, 11);
        assert!(reloaded.comparator_dirty() && reloaded.unsaved(&saved));
        assert!(
            reloaded
                .apply(&saved, |_| panic!("stale edit committed"))
                .is_err()
        );
        assert!(HopperBlockEntity::put_back(&*reloaded, 255, one).is_none());
        assert!(reloaded.get_stack(255).are_equal(&approved));
        assert_ne!(
            snapshot(&reloaded).get_long(VERSION),
            saved.get_long(VERSION)
        );
        reloaded.clear_dirty();
        assert!(!reloaded.unsaved(&snapshot(&reloaded)));
        reloaded.detach();
        assert!(reloaded.get_stack(255).is_empty());
        assert!(!reloaded.update_stack(255, &mut |_| panic!("detached slot")));
    }

    #[test]
    fn inventory_edits_are_local_and_do_not_split_a_click() {
        let slots = Slots::new(9, None, 1).unwrap();
        let other = Slots::new(9, None, 1).unwrap();
        let menu = MenuAccess(slots.clone());
        slots.set_stack(5, ItemStack::new(64, &Item::BRICK));
        let old = snapshot(&slots);
        let edit = slots.edit();
        let stack = menu.get_stack(5);
        assert!(HopperBlockEntity::take_one(&*slots, 5, &stack).is_none());
        assert!(slots.apply(&old, |_| panic!("busy")).is_err());
        other.set_stack(1, ItemStack::new(3, &Item::BRICK));
        assert_eq!(other.remove_stack(1).item_count, 3);
        drop(edit);
        std::thread::scope(|scope| {
            let direct = scope.spawn(|| {
                for _ in 0..32 {
                    assert_eq!(slots.remove_stack_specific(5, 1).item_count, 1);
                }
            });
            for _ in 0..32 {
                let _edit = slots.edit();
                let mut stack = menu.get_stack(5);
                assert!(!stack.is_empty());
                assert_eq!(stack.split(1).item_count, 1);
                menu.set_stack(5, stack);
            }
            direct.join().unwrap();
        });
        assert!(slots.is_empty());
        assert!(slots.apply(&old, |_| panic!("stale")).is_err());
    }

    #[test]
    fn replacement_owns_the_drops_before_any_external_calls() {
        let slots = Slots::new(9, None, 41).unwrap();
        slots.set_stack(0, ItemStack::new(5, &Item::BRICK));
        slots.set_stack(8, ItemStack::new(2, &Item::SUGAR));
        let old = snapshot(&slots);
        let drops = slots.take_on_replacement();
        assert_eq!(drops[0].item_count, 5);
        assert_eq!(drops[8].item_count, 2);
        assert_eq!(drops.iter().filter(|s| !s.is_empty()).count(), 2);
        assert!(slots.operation.try_lock().is_ok());
        for index in [0, 8] {
            slots.set_stack(index, ItemStack::new(9, &Item::BRICK));
            assert!(slots.get_stack(index).is_empty());
            assert!(slots.remove_stack(index).is_empty());
            assert!(!slots.update_stack(index, &mut |_| panic!("detached")));
        }
        assert!(slots.apply(&old, |_| panic!("detached")).is_err());
        assert!(slots.take_on_replacement().is_empty());
        slots.detach();
        assert!(slots.is_empty());

        let unloading = Slots::new(9, Some(&old), 0).unwrap();
        unloading.detach();
        assert_eq!(snapshot(&unloading), old);
        assert!(unloading.take_on_replacement().is_empty());
        assert_eq!(snapshot(&unloading), old);
    }

    #[test]
    fn snapshots_observe_whole_menu_moves() {
        let slots = Slots::new(9, None, 1).unwrap();
        let menu = MenuAccess(slots.clone());
        slots.set_stack(0, ItemStack::new(3, &Item::BRICK));
        std::thread::scope(|scope| {
            let reader = scope.spawn(|| {
                for _ in 0..128 {
                    let tag = snapshot(&slots);
                    let items = tag.get_list("Items").unwrap();
                    assert_eq!(items.len(), 1);
                    assert_eq!(
                        items[0]
                            .extract_compound()
                            .unwrap()
                            .get_numeric_int("count"),
                        Some(3)
                    );
                }
            });
            for i in 0..128 {
                let _edit = slots.edit();
                let stack = menu.remove_stack(i % 2);
                std::thread::yield_now();
                menu.set_stack(1 - i % 2, stack);
            }
            reader.join().unwrap();
        });
    }

    #[test]
    fn edits_validate_before_commit() {
        let slots = Slots::new(9, None, 123).unwrap();
        let desired = Slots::new(9, None, 123).unwrap();
        desired.set_stack(2, ItemStack::new(5, &Item::BRICK));
        let mut tag = snapshot(&desired);
        tag.put("inventory_revision", NbtTag::Long(123));
        let mut missing = tag.clone();
        missing.child_tags.remove(VERSION);
        let mut duplicate = tag.clone();
        let cell = duplicate.get_list("Items").unwrap()[0].clone();
        duplicate.put("Items", NbtTag::List(vec![cell.clone(), cell.clone()]));
        let mut outside = tag.clone();
        let mut entry = cell.extract_compound().unwrap().clone();
        entry.put("Slot", NbtTag::Byte(9));
        outside.put("Items", NbtTag::List(vec![NbtTag::Compound(entry)]));
        for wrong in [missing, duplicate, outside] {
            assert!(
                slots
                    .apply(&wrong, |_| panic!("invalid edit committed"))
                    .is_err()
            );
            assert!(slots.is_empty());
        }
        let lock = slots.operation.lock().unwrap();
        assert!(
            slots
                .apply(&tag, |_| panic!("busy edit committed"))
                .is_err()
        );
        assert!(
            HopperBlockEntity::take_one(&*slots, 2, &ItemStack::new(5, &Item::BRICK)).is_none()
        );
        drop(lock);
        assert!(slots.apply(&tag, |changed| changed).unwrap());
        assert_eq!(slots.get_stack(2).item_count, 5);
        assert!(!slots.apply(&snapshot(&slots), |changed| changed).unwrap());
        assert!(slots.apply(&tag, |_| true).is_err());
        assert!(slots.get_stack(9).is_empty());
    }

    #[test]
    fn vanilla_menu_layouts_match_the_exact_inventory() {
        for count in [9, 18, 27, 36, 45, 54] {
            assert!(window(count, 9).is_some());
        }
        assert_eq!(window(9, 3), Some(WindowType::Generic3x3));
        assert_eq!(window(5, 5), Some(WindowType::Hopper));
        for (count, columns) in [(10, 9), (27, 3), (0, 0), (63, 9), (27, 5)] {
            assert!(window(count, columns).is_none());
        }
    }
}
