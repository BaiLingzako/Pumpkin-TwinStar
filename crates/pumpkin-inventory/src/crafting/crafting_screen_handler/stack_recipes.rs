//! Frozen shapeless recipes with exact per-stack components.
use super::{ItemStack, RecipeResult};
use std::{collections::HashMap, sync::OnceLock};

pub type Input = (ItemStack, Option<ItemStack>);

struct Recipe {
    owner: String,
    ingredients: Box<[Input]>,
    output: ItemStack,
}

#[derive(Default)]
pub struct Book {
    rows: HashMap<[u16; 9], Vec<Recipe>>,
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
        let rows = self.rows.entry(key).or_default();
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
        let mut grid = self.grid(size)?;
        for (pos, item) in stacks {
            grid.put(*pos, item.clone());
        }
        grid.lookup(stacks.len())
    }

    fn grid(&self, size: usize) -> Option<Grid<'_>> {
        if size > 9 {
            return None;
        }
        Some(Grid {
            book: self,
            size,
            slots: [const { None }; 9],
        })
    }
}

pub(super) struct Grid<'a> {
    book: &'a Book,
    size: usize,
    slots: [Option<ItemStack>; 9],
}

pub(super) fn grid(size: usize) -> Option<Grid<'static>> {
    ACTIVE.get()?.grid(size)
}

impl Grid<'_> {
    pub(super) fn put(&mut self, index: usize, stack: ItemStack) {
        self.slots[index] = Some(stack);
    }

    pub(super) fn lookup(&self, count: usize) -> Option<RecipeResult> {
        if count > self.size || self.book.counts & (1 << count) == 0 {
            return None;
        }
        let slots = &self.slots[..self.size];
        let rows = self.book.rows.get(&signature(slots.iter().flatten()))?;
        rows.iter().find_map(|row| {
            let positions = row.positions(
                slots
                    .iter()
                    .enumerate()
                    .filter_map(|(i, item)| item.as_ref().map(|item| (i, item))),
            )?;
            let mut returns = vec![None; self.size];
            for ((_, remainder), slot) in row.ingredients.iter().zip(positions) {
                returns[slot] = remainder.clone();
            }
            Some(RecipeResult::from_stack(row.output.clone(), Some(returns)))
        })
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
