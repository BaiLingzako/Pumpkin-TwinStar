//! Frozen shapeless recipes with exact per-stack components.
use super::{ItemStack, RecipeResult};
use pumpkin_data::data_component_impl::{CustomDataImpl, DamageImpl};
use pumpkin_nbt::{NbtCompound, tag::NbtTag};
use rustc_hash::FxBuildHasher;
use std::{collections::HashMap, hash::BuildHasher, sync::OnceLock};

type Variants = HashMap<u64, Vec<Recipe>>;

// Order-independent hints for common scalar fields. Deeper data and
// collisions are resolved by the full component comparison in positions().
fn fields(tag: &NbtCompound, nested: bool) -> u64 {
    if tag.child_tags.len() > 16 {
        return 0;
    }
    tag.child_tags.iter().fold(0, |acc, (k, v)| {
        let part = match v {
            NbtTag::Byte(i) => FxBuildHasher.hash_one((k, i)),
            NbtTag::Short(i) => FxBuildHasher.hash_one((k, i)),
            NbtTag::Int(i) => FxBuildHasher.hash_one((k, i)),
            NbtTag::Long(i) => FxBuildHasher.hash_one((k, i)),
            NbtTag::String(s) => FxBuildHasher.hash_one((k, s)),
            NbtTag::Compound(c) if !nested => FxBuildHasher.hash_one((k, fields(c, true))),
            _ => 0,
        };
        acc.wrapping_add(part)
    })
}

fn variant<'a>(items: impl Iterator<Item = &'a ItemStack>) -> u64 {
    items.filter(|s| !s.patch.is_empty()).fold(0, |acc, s| {
        let data = s
            .get_data_component::<CustomDataImpl>()
            .map(|v| fields(&v.data, false));
        let damage = s.get_data_component::<DamageImpl>();
        acc.wrapping_add(FxBuildHasher.hash_one((s.item.id, s.patch.len(), damage, data)))
    })
}

pub type Input = (ItemStack, Option<ItemStack>);

struct Recipe {
    owner: String,
    ingredients: Box<[Input]>,
    output: ItemStack,
}

#[derive(Default)]
pub struct Book {
    rows: HashMap<[u16; 9], Variants>,
    counts: u16,
}

static ACTIVE: OnceLock<Book> = OnceLock::new();

fn signature<'a>(items: impl Iterator<Item = &'a ItemStack>) -> [u16; 9] {
    let mut ids = [0; 9];
    for (id, stack) in ids.iter_mut().zip(items) {
        *id = stack.item.id;
    }
    ids.sort_unstable();
    ids
}

impl Recipe {
    fn positions<'a>(
        &self,
        stacks: impl Iterator<Item = (usize, &'a ItemStack)>,
    ) -> Option<[usize; 9]> {
        let mut slots = [usize::MAX; 9];
        for (slot, stack) in stacks {
            let index = self
                .ingredients
                .iter()
                .enumerate()
                .position(|(i, (ingredient, _))| {
                    slots[i] == usize::MAX && ingredient.are_items_and_components_equal(stack)
                })?;
            slots[index] = slot;
        }
        Some(slots)
    }
}

fn check(stack: &ItemStack, single: bool) -> Result<(), String> {
    if stack.is_empty()
        || stack.item_count > stack.get_max_stack_size()
        || (single && stack.item_count != 1)
        || !stack
            .to_nbt()
            .and_then(|tag| ItemStack::read_item_stack(&tag))
            .is_some_and(|roundtrip| stack.are_equal(&roundtrip))
    {
        return Err(format!(
            "invalid stack in crafting recipe: {}",
            stack.item.full_key()
        ));
    }
    Ok(())
}

impl Book {
    /// # Errors
    /// Rejects non-persistent inputs, invalid counts and conflicting recipes.
    pub fn insert(
        &mut self,
        owner: &str,
        ingredients: Vec<Input>,
        output: ItemStack,
    ) -> Result<(), String> {
        let count = ingredients.len();
        if !(1..=9).contains(&count) {
            return Err("expected 1 to 9 ingredients".into());
        }
        for (item, remainder) in &ingredients {
            check(item, true)?;
            if let Some(stack) = remainder {
                check(stack, true)?;
            }
        }
        check(&output, false)?;
        let key = signature(ingredients.iter().map(|p| &p.0));
        let sub = variant(ingredients.iter().map(|p| &p.0));
        let rows = self
            .rows
            .entry(key)
            .or_default()
            .entry(sub)
            .or_insert_with(|| Vec::with_capacity(1));
        if let Some(other) = rows.iter().find(|r| {
            r.positions(ingredients.iter().enumerate().map(|(i, p)| (i, &p.0)))
                .is_some()
        }) {
            return Err(format!(
                "stack recipe already registered by {}",
                other.owner
            ));
        }
        let recipe = Recipe {
            owner: owner.to_owned(),
            ingredients: ingredients.into_boxed_slice(),
            output,
        };
        let returns: Option<Vec<_>> = recipe
            .ingredients
            .iter()
            .map(|(item, rest)| rest.clone().or_else(|| item.crafting_remainder()))
            .collect();
        if returns.is_some_and(|stacks| recipe.positions(stacks.iter().enumerate()).is_some()) {
            return Err("crafting recipe returns all inputs unchanged".into());
        }
        rows.push(recipe);
        self.counts |= 1 << count;
        Ok(())
    }

    /// # Errors
    /// Returns an error if another table was already installed.
    pub fn freeze(self) -> Result<(), &'static str> {
        if !self.rows.is_empty() {
            ACTIVE
                .set(self)
                .map_err(|_| "stack recipes already installed")?;
        }
        Ok(())
    }

    #[cfg(test)]
    fn resolve(&self, size: usize, stacks: &[(usize, ItemStack)]) -> Option<RecipeResult> {
        let mut items = vec![ItemStack::EMPTY.clone(); size];
        for (pos, stack) in stacks {
            items[*pos] = stack.clone();
        }
        self.lookup(&items, stacks.len())
    }

    fn lookup(&self, items: &[ItemStack], count: usize) -> Option<RecipeResult> {
        if items.len() > 9 || count > items.len() || self.counts & (1 << count) == 0 {
            return None;
        }
        let slots = items
            .iter()
            .enumerate()
            .filter(|(_, item)| !item.is_empty());
        let rows = self
            .rows
            .get(&signature(slots.clone().map(|(_, item)| item)))?
            .get(&variant(slots.clone().map(|(_, item)| item)))?;
        rows.iter().find_map(|row| {
            let positions = row.positions(slots.clone())?;
            let mut returns = vec![None; items.len()];
            for ((_, remainder), slot) in row.ingredients.iter().zip(positions) {
                returns[slot] = remainder.clone();
            }
            Some(RecipeResult::from_stack(row.output.clone(), Some(returns)))
        })
    }
}

pub(super) struct Grid<'a> {
    pub(super) items: &'a [ItemStack],
    pub(super) width: usize,
}

impl Grid<'_> {
    pub(super) fn size(&self) -> usize {
        self.items.len()
    }

    pub(super) fn get_width(&self) -> usize {
        self.width
    }

    pub(super) fn get_height(&self) -> usize {
        self.items.len() / self.width
    }

    pub(super) fn get_stack(&self, index: usize) -> ItemStack {
        self.items[index].clone()
    }

    pub(super) fn lookup(&self, count: usize) -> Option<RecipeResult> {
        ACTIVE.get()?.lookup(self.items, count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pumpkin_data::{data_component_impl::DamageImpl, item::Item};
    fn stack(item: &'static Item) -> ItemStack {
        ItemStack::new(1, item)
    }
    fn tool(value: i32) -> ItemStack {
        let mut x = stack(&Item::IRON_AXE);
        x.set_data_component(DamageImpl { damage: value });
        x
    }

    #[test]
    fn shaped_rows_match_the_occupied_rectangle() {
        use super::super::{GenericRecipe, recipe_matches};
        use pumpkin_data::recipes::RecipeCategoryTypes;
        use pumpkin_protocol::codec::recipe::{
            OwnedCraftingRecipe, OwnedRecipeIngredient, OwnedRecipeResult,
        };

        let mut items = vec![ItemStack::EMPTY.clone(); 9];
        items[5] = stack(&Item::APPLE);
        items[8] = stack(&Item::APPLE);
        let grid = Grid {
            items: &items,
            width: 3,
        };
        let matches = |second: &str| {
            let recipe = OwnedCraftingRecipe::Shaped {
                recipe_id: None,
                category: RecipeCategoryTypes::Misc,
                group: None,
                show_notification: false,
                key: vec![('A', OwnedRecipeIngredient::Simple("minecraft:apple".into()))],
                pattern: vec!["A".into(), second.into()],
                result: OwnedRecipeResult {
                    item_id: "minecraft:bread".into(),
                    count: 1,
                },
            };
            recipe_matches(GenericRecipe::Dynamic(&recipe), 2, 1, 2, 1, 2, &grid).is_some()
        };
        assert!(matches("A"));
        assert!(!matches("A "));
        assert!(!matches(""));
    }

    #[test]
    fn stack_recipes_preserve_components_and_return_to_input_slots() {
        let mut book = Book::default();
        for n in 1..=3 {
            let inputs = vec![
                (tool(n), Some(tool(n + 1))),
                (stack(&Item::WATER_BUCKET), Some(stack(&Item::WATER_BUCKET))),
                (stack(&Item::MILK_BUCKET), None),
            ];
            book.insert("sample", inputs.clone(), tool(n + 4)).unwrap();
            let mut duplicate = inputs;
            duplicate.reverse();
            assert!(
                book.insert("second", duplicate, stack(&Item::STONE))
                    .is_err()
            );
        }
        let grid = [
            (2, stack(&Item::WATER_BUCKET)),
            (3, tool(2)),
            (7, stack(&Item::MILK_BUCKET)),
        ];
        let out = book.resolve(9, &grid).unwrap();
        assert!(out.to_item_stack().are_equal(&tool(6)));
        for ((pos, ingredient), expected) in
            grid.iter()
                .zip([stack(&Item::WATER_BUCKET), tool(3), stack(&Item::BUCKET)])
        {
            assert!(
                out.remaining_item_for_slot(*pos, ingredient)
                    .unwrap()
                    .are_equal(&expected)
            );
        }
        let mut wrong = grid;
        wrong[1].1 = tool(8);
        assert!(book.resolve(9, &wrong).is_none());
        assert!(book.resolve(9, &wrong[0..2]).is_none());
    }

    #[test]
    fn stack_variants_keep_order_independent_exact_matching() {
        fn marked(n: i32, value: f32, reverse: bool) -> ItemStack {
            let mut stack = stack(&Item::PAPER);
            let mut label = NbtCompound::new();
            if reverse {
                label.put_float("value", value);
                label.put_int("index", n);
            } else {
                label.put_int("index", n);
                label.put_float("value", value);
            }
            let mut data = NbtCompound::new();
            data.put_compound("sample", label);
            stack.set_data_component(CustomDataImpl::new(data));
            stack
        }

        let mut book = Book::default();
        for (n, value, result) in [(1, 0.5, 1), (1, 1.5, 2), (2, 0.5, 3)] {
            let inputs = vec![(tool(1), None), (marked(n, value, false), None)];
            book.insert("sample", inputs, tool(result)).unwrap();
            let reverse = vec![(marked(n, value, true), None), (tool(1), None)];
            assert!(book.insert("other", reverse, tool(4)).is_err());
            let grid = [(0, marked(n, value, true).copy_with_count(4)), (2, tool(1))];
            let output = book.resolve(4, &grid).unwrap();
            assert!(output.to_item_stack().are_equal(&tool(result)));
        }
        let missing = [(1, tool(1)), (2, marked(1, 2.5, false))];
        assert!(book.resolve(4, &missing).is_none());
    }

    #[test]
    fn stack_recipes_require_one_item_per_slot_and_real_outputs() {
        let mut book = Book::default();
        let good = stack(&Item::BRICK);
        let pair = good.copy_with_count(2);
        for group in [
            vec![],
            vec![(good.clone(), None); 10],
            vec![(ItemStack::EMPTY.clone(), None)],
            vec![(pair.clone(), None)],
            vec![(good.clone(), Some(pair.clone()))],
        ] {
            assert!(book.insert("a", group, good.clone()).is_err());
        }
        assert!(
            book.insert("a", vec![(good.clone(), None)], ItemStack::EMPTY.clone())
                .is_err()
        );
        let other = stack(&Item::STONE);
        for unchanged in [
            vec![(good.clone(), Some(good.clone()))],
            vec![
                (good.clone(), Some(other.clone())),
                (other.clone(), Some(good.clone())),
            ],
        ] {
            assert!(book.insert("a", unchanged, good.clone()).is_err());
        }
        let group = vec![(good.clone(), None), (good.clone(), None)];
        book.insert("a", group, pair.clone()).unwrap();
        let out = book.resolve(4, &[(1, pair.clone()), (2, good)]).unwrap();
        assert!(out.to_item_stack().are_equal(&pair));
    }
}
