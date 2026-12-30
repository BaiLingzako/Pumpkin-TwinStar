//! Process-lifetime Java items. Only the dedicated host installs this table.
//! A cdylib has its own statics and must request host lookups over the bridge.
use crate::{
    data_component::DataComponent,
    data_component_impl::{DataComponentImpl, ItemModelImpl, ItemNameImpl, MaxStackSizeImpl},
    item::Item,
};
use std::{borrow::Cow, collections::BTreeMap, sync::OnceLock};

type Component = (DataComponent, &'static dyn DataComponentImpl);

pub type Defaults = Vec<(DataComponent, Box<dyn DataComponentImpl>)>;

struct Entry {
    id: u16,
    model: ItemModelImpl,
    name: ItemNameImpl,
    stack: MaxStackSizeImpl,
    remainder: Option<u16>,
    defaults: Box<[(DataComponent, Box<dyn DataComponentImpl>)]>,
    components: OnceLock<Box<[Component]>>,
    item: OnceLock<Item>,
}

static ENTRIES: OnceLock<Box<[Entry]>> = OnceLock::new();

impl Entry {
    fn item(&'static self) -> &'static Item {
        self.item.get_or_init(|| {
            let components = self.components.get_or_init(|| {
                let mut parts: Vec<Component> = Item::BRICK
                    .components
                    .iter()
                    .map(|&(kind, default)| {
                        let value: &'static dyn DataComponentImpl = match kind {
                            DataComponent::ItemModel => &self.model,
                            DataComponent::ItemName => &self.name,
                            DataComponent::MaxStackSize => &self.stack,
                            _ => default,
                        };
                        (kind, value)
                    })
                    .collect();
                for (kind, value) in &self.defaults {
                    if let Some((_, current)) = parts.iter_mut().find(|(id, _)| id == kind) {
                        *current = value.as_ref();
                    } else {
                        parts.push((*kind, value.as_ref()));
                    }
                }
                parts.into_boxed_slice()
            });
            Item {
                id: self.id,
                registry_key: self.model.id.as_ref(),
                crafting_remainder: self
                    .remainder
                    .map(|id| Item::from_id(id).expect("validated crafting remainder")),
                components,
            }
        })
    }
}

/// Freeze exactly once, in full resource-key order, before opening any world.
///
/// # Errors
/// Rejects collisions with the base registry, invalid sizes, overflow or a second install.
pub fn install(items: BTreeMap<String, u8>) -> Result<(), &'static str> {
    register(items, |_| false)
}

pub fn register(
    items: BTreeMap<String, u8>,
    is_block: impl Fn(&str) -> bool,
) -> Result<(), &'static str> {
    register_with_defaults(items, is_block, BTreeMap::new(), BTreeMap::new())
}

fn remainder_order(
    entries: &mut [Entry],
    links: BTreeMap<String, String>,
) -> Result<Vec<usize>, &'static str> {
    if links.is_empty() {
        return Ok(Vec::new());
    }
    let find = |key: &str| {
        entries
            .binary_search_by(|entry| entry.model.id.as_ref().cmp(key))
            .map_err(|_| "unknown crafting remainder item")
    };
    let mut binding = Vec::with_capacity(links.len());
    for (key, target) in links {
        let index = find(&key)?;
        let id = if target.starts_with("minecraft:") {
            Item::from_registry_key(&target)
                .filter(|item| item.id < Item::VANILLA_COUNT && item.id != Item::AIR.id)
                .ok_or("invalid vanilla crafting remainder")?
                .id
        } else {
            entries[find(&target)?].id
        };
        binding.push((index, id));
    }
    let mut state = vec![0_u8; entries.len()];
    let mut order = Vec::with_capacity(binding.len());
    let mut path = Vec::new();
    for (i, id) in binding {
        entries[i].remainder = Some(id);
    }
    for i in 0..entries.len() {
        if entries[i].remainder.is_none() {
            continue;
        }
        let mut at = i;
        loop {
            if state[at] == 2 {
                break;
            }
            if state[at] == 1 {
                return Err("cyclic crafting remainder");
            }
            state[at] = 1;
            path.push(at);
            let Some(next) = entries[at]
                .remainder
                .and_then(|id| id.checked_sub(Item::VANILLA_COUNT))
            else {
                break;
            };
            at = usize::from(next);
        }
        while let Some(at) = path.pop() {
            state[at] = 2;
            order.push(at);
        }
    }
    Ok(order)
}

pub fn register_with_defaults(
    items: BTreeMap<String, u8>,
    is_block: impl Fn(&str) -> bool,
    mut defaults: BTreeMap<String, Defaults>,
    remainders: BTreeMap<String, String>,
) -> Result<(), &'static str> {
    let mut entries = Vec::with_capacity(items.len());
    for (key, size) in items {
        let (prefix, path) = key.split_once(':').ok_or("missing namespace")?;
        if crate::item::Item::from_registry_key(&key).is_some()
            || prefix.is_empty()
            || prefix == "minecraft"
            || path.is_empty()
            || path.contains(':')
            || !(1..=64).contains(&size)
        {
            return Err("invalid extension item");
        }
        let id = u16::try_from(usize::from(Item::VANILLA_COUNT) + entries.len())
            .map_err(|_| "item id overflow")?;
        let kind = if is_block(&key) { "block" } else { "item" };
        entries.push(Entry {
            id,
            name: ItemNameImpl {
                name: Cow::Owned(format!("{kind}.{prefix}.{}", path.replace('/', "."))),
            },
            remainder: None,
            defaults: defaults.remove(&key).unwrap_or_default().into_boxed_slice(),
            model: ItemModelImpl {
                id: Cow::Owned(key),
            },
            stack: MaxStackSizeImpl { size },
            components: OnceLock::new(),
            item: OnceLock::new(),
        });
    }
    if !defaults.is_empty() {
        return Err("unbound item components");
    }
    let order = remainder_order(&mut entries, remainders)?;
    ENTRIES
        .set(entries.into_boxed_slice())
        .map_err(|_| "item table already frozen")?;
    let entries = ENTRIES.get().expect("item table installed");
    for i in order {
        entries[i].item();
    }
    Ok(())
}

pub(crate) fn by_id(id: u16) -> Option<&'static Item> {
    let index = id.checked_sub(Item::VANILLA_COUNT)?;
    ENTRIES.get()?.get(usize::from(index)).map(Entry::item)
}

pub(crate) fn by_name(key: &str) -> Option<&'static Item> {
    let entries = ENTRIES.get()?;
    let index = entries
        .binary_search_by(|entry| entry.model.id.as_ref().cmp(key))
        .ok()?;
    Some(entries[index].item())
}

impl Item {
    /// Vanilla entries use unqualified paths internally. Save canonical keys for both.
    #[must_use]
    pub fn full_key(&self) -> String {
        if self.id >= Self::VANILLA_COUNT {
            self.registry_key.to_owned()
        } else {
            format!("minecraft:{}", self.registry_key)
        }
    }

    #[must_use]
    pub fn matches_key(&self, key: &str) -> bool {
        if self.id >= Self::VANILLA_COUNT {
            key == self.registry_key
        } else {
            key.strip_prefix("minecraft:").unwrap_or(key) == self.registry_key
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::item_stack::ItemStack;

    #[test]
    fn frozen_items_keep_their_namespace_in_both_stack_codecs() {
        let base = Item::VANILLA_COUNT;
        assert!(Item::from_id(base).is_none());
        assert!(install(BTreeMap::from([("minecraft:stone".to_owned(), 12)])).is_err());
        for bad in [
            BTreeMap::from([
                ("t:a".to_owned(), "t:b".to_owned()),
                ("t:b".to_owned(), "t:a".to_owned()),
            ]),
            BTreeMap::from([("t:a".to_owned(), "t:a".to_owned())]),
            BTreeMap::from([("t:a".to_owned(), "t:missing".to_owned())]),
            BTreeMap::from([("t:a".to_owned(), "minecraft:air".to_owned())]),
            BTreeMap::from([("t:a".to_owned(), "minecraft:missing".to_owned())]),
        ] {
            assert!(
                register_with_defaults(
                    BTreeMap::from([("t:a".to_owned(), 32), ("t:b".to_owned(), 32)]),
                    |_| false,
                    BTreeMap::new(),
                    bad
                )
                .is_err()
            );
        }
        let profile: Defaults = vec![(
            DataComponent::Enchantable,
            Box::new(crate::data_component_impl::EnchantableImpl { value: 11 }),
        )];
        register_with_defaults(
            BTreeMap::from([
                ("zz:gear".to_owned(), 64),
                ("aa:gear".to_owned(), 16),
                ("zz:tools/gear".to_owned(), 8),
            ]),
            |name| name.ends_with(":gear"),
            BTreeMap::from([("zz:tools/gear".to_owned(), profile)]),
            BTreeMap::from([
                ("aa:gear".to_owned(), "zz:tools/gear".to_owned()),
                ("zz:tools/gear".to_owned(), "minecraft:bucket".to_owned()),
            ]),
        )
        .unwrap();
        assert!(install(BTreeMap::new()).is_err());
        let first = Item::from_id(base).unwrap();
        let result = ItemStack::new(2, first).crafting_remainder().unwrap();
        assert_eq!(result.item_count, 1);
        assert_eq!(result.item.id, base + 2);
        assert_eq!(result.crafting_remainder().unwrap().item, &Item::BUCKET);
        assert!(
            Item::from_id(base + 1)
                .unwrap()
                .crafting_remainder
                .is_none()
        );
        assert!(Item::from_registry_key("gear").is_none());
        assert!(Item::from_registry_key("minecraft:aa:gear").is_none());
        assert!(Item::from_id(base + 3).is_none());
        assert_eq!(ENTRIES.get().unwrap()[2].name.name, "item.zz.tools.gear");
        assert_eq!(ENTRIES.get().unwrap()[1].name.name, "block.zz.gear");
        #[cfg(feature = "block")]
        crate::extra_blocks::verify_installation();
        for (id, key, limit) in [
            (Item::BRICK.id, "minecraft:brick", 64),
            (base, "aa:gear", 16),
            (base + 1, "zz:gear", 64),
            (base + 2, "zz:tools/gear", 8),
        ] {
            let item = Item::from_registry_key(key).unwrap();
            assert_eq!(item.id, id);
            assert!(item.matches_key(key));
            assert!(!item.matches_key(&format!("minecraft:{key}")));
            assert!(!item.matches_key("gear"));
            assert_eq!(Item::from_id(id).unwrap().full_key(), key);
            let stack = ItemStack::new(12, item);
            assert_eq!(stack.get_max_stack_size(), limit);
            let nbt = stack.to_nbt().unwrap();
            assert_eq!(nbt.get_string("id"), Some(key));
            let restored = ItemStack::read_item_stack(&nbt).unwrap();
            assert_eq!(restored.item, item);
            assert_eq!(restored.item_count, 12);
            assert!(restored.patch.is_empty());
            assert_eq!(
                restored
                    .get_data_component::<crate::data_component_impl::EnchantableImpl>()
                    .map(|v| v.value),
                (key == "zz:tools/gear").then_some(11)
            );
            let template = stack.write_item_stack_template();
            assert_eq!(
                ItemStack::read_item_stack_template(&template).unwrap().item,
                item
            );
        }
    }
}
