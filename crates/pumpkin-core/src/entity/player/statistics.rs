use pumpkin_data::{Block, BlockId, item::Item};
pub use pumpkin_data::statistic::{CustomStatistic, StatisticCategory};
use pumpkin_nbt::compound::NbtCompound;
use pumpkin_nbt::tag::NbtTag;
use rustc_hash::FxHashMap;

#[derive(Default)]
pub struct Statistics {
    /// (Category ID, Statistic ID) -> Value
    pub stats: FxHashMap<(i32, i32), i32>,
}

const fn item_category(category: i32) -> bool {
    matches!(
        StatisticCategory::from_i32(category),
        Some(
            StatisticCategory::Crafted
                | StatisticCategory::Used
                | StatisticCategory::Broken
                | StatisticCategory::PickedUp
                | StatisticCategory::Dropped
        )
    )
}

impl Statistics {
    pub fn increment(&mut self, category: StatisticCategory, stat: i32, amount: i32) {
        let entry = self.stats.entry((category as i32, stat)).or_insert(0);
        *entry = entry.saturating_add(amount);
    }

    pub fn increment_custom(&mut self, stat: CustomStatistic, amount: i32) {
        self.increment(StatisticCategory::Custom, stat as i32, amount);
    }

    pub fn set(&mut self, category: StatisticCategory, stat: i32, value: i32) {
        self.stats.insert((category as i32, stat), value);
    }

    #[must_use]
    pub fn get(&self, category: StatisticCategory, stat: i32) -> i32 {
        *self.stats.get(&(category as i32, stat)).unwrap_or(&0)
    }

    pub fn write_nbt(&self, nbt: &mut NbtCompound) {
        let mut stats_compound = NbtCompound::new();
        for ((category, stat), value) in &self.stats {
            if *category == StatisticCategory::Mined as i32
                && *stat >= i32::from(BlockId::COUNT)
                && let Some(id) = u16::try_from(*stat).ok().and_then(BlockId::registered)
            {
                stats_compound.put_int(&format!("{category}:{}", id.to_block().name), *value);
                continue;
            }
            if *stat >= i32::from(Item::VANILLA_COUNT)
                && item_category(*category)
                && let Some(item) = u16::try_from(*stat).ok().and_then(Item::from_id)
            {
                stats_compound.put_int(&format!("{category}:{}", item.registry_key), *value);
            } else {
                stats_compound.put_int(&format!("{category}:{stat}"), *value);
            }
        }
        nbt.put_compound("Statistics", stats_compound);
    }

    pub fn read_nbt(&mut self, nbt: &NbtCompound) {
        if let Some(stats_compound) = nbt.get_compound("Statistics") {
            for (key, tag) in &stats_compound.child_tags {
                if let (NbtTag::Int(value), Some((cat, key))) = (tag, key.split_once(':'))
                    && let Ok(category) = cat.parse::<i32>()
                    && let Some(stat) = key.parse::<i32>().ok().or_else(|| {
                        if category == StatisticCategory::Mined as i32 {
                            let id = Block::from_name(key)?.id.as_u16();
                            return (id >= BlockId::COUNT).then_some(i32::from(id));
                        }
                        let item = Item::from_registry_key(key)?;
                        (item_category(category) && item.id >= Item::VANILLA_COUNT)
                            .then_some(i32::from(item.id))
                    })
                {
                    self.stats.insert((category, stat), *value);
                }
            }
        }
    }
}
