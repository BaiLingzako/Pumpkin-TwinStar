use crate::{
    block::{
        BlockBehaviour, GetComparatorOutputArgs, GetStateForNeighborUpdateArgs,
        OnNeighborUpdateArgs, OnPlaceArgs, OnScheduledTickArgs, PlacedArgs, RandomTickArgs,
        container_comparator_output,
    },
    world::World,
};
use crossbeam::queue::ArrayQueue;
use pumpkin_data::{
    BlockId, BlockStateId,
    extra_blocks::{self, Wake},
    fluid::Fluid,
};
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::{
    chunk::{ChunkData, io::Dirtiable},
    tick::TickPriority,
};
use std::sync::{
    Arc, LazyLock, OnceLock,
    atomic::{AtomicU64, Ordering},
};

const LIMIT: usize = 1024;
const BACKLOG: usize = 4096;
type Notice = (BlockPos, BlockId);
type Ticket = (BlockId, u64);
type Channel<T> = OnceLock<Box<ArrayQueue<T>>>;

#[derive(Default)]
struct Inbox {
    scheduled: Channel<(BlockPos, Ticket)>,
    sequence: AtomicU64,
    random: OnceLock<Channel<Notice>>,
}

#[derive(Default)]
pub(crate) struct Queues {
    inboxes: OnceLock<Box<[Inbox]>>,
}

fn claim(chunk: &ChunkData, pos: BlockPos, (block, ticket): Ticket) -> bool {
    if chunk.block_ticks.claim(pos, block.to_block(), ticket) {
        chunk.mark_dirty(true);
        return true;
    }
    false
}

impl Queues {
    fn inbox(&self, index: usize) -> &Inbox {
        &self.inboxes.get_or_init(|| {
            (0..extra_blocks::author_count())
                .map(|_| Inbox::default())
                .collect()
        })[index]
    }

    fn sample(&self, index: usize, notice: Notice) {
        if let Some(subscription) = self
            .inboxes
            .get()
            .and_then(|boxes| boxes[index].random.get())
        {
            let queue = subscription.get_or_init(|| Box::new(ArrayQueue::new(BACKLOG)));
            let _ = queue.push(notice);
        }
    }

    fn offer(&self, index: usize, chunk: &ChunkData, (pos, block): Notice) -> bool {
        let inbox = self.inbox(index);
        let queue = inbox
            .scheduled
            .get_or_init(|| Box::new(ArrayQueue::new(BACKLOG)));
        if queue.is_full() {
            return false;
        }
        let id = inbox.sequence.fetch_add(1, Ordering::Relaxed);
        if !chunk.block_ticks.defer(pos, block.to_block(), id) {
            return true;
        }
        chunk.mark_dirty(true);
        if queue.push((pos, (block, id))).is_err() {
            claim(chunk, pos, (block, id));
            return false;
        }
        true
    }

    fn take<T>(
        &self,
        index: usize,
        random: bool,
        maximum: u32,
        state_at: impl Fn(&BlockPos, Option<Ticket>) -> Option<BlockStateId>,
        map: impl Fn(BlockPos, u16) -> T,
    ) -> Vec<T> {
        if random {
            let subscription = self.inbox(index).random.get_or_init(OnceLock::new);
            let Some(queue) = subscription.get() else {
                return Vec::new();
            };
            return drain(
                queue,
                maximum,
                |pos, block| {
                    state_at(pos, None).filter(|state| {
                        state.to_block_id() == block && state.to_state().has_random_ticks()
                    })
                },
                map,
            );
        }
        let Some(queue) = self
            .inboxes
            .get()
            .and_then(|boxes| boxes[index].scheduled.get())
        else {
            return Vec::new();
        };
        drain(
            queue,
            maximum,
            |pos, ticket| {
                state_at(pos, Some(ticket)).filter(|state| state.to_block_id() == ticket.0)
            },
            map,
        )
    }
}

struct Extension;

pub(crate) fn behaviour(id: BlockId) -> Option<&'static Arc<dyn BlockBehaviour>> {
    static EXTENSION: LazyLock<Arc<dyn BlockBehaviour>> = LazyLock::new(|| Arc::new(Extension));
    extra_blocks::owner_index(id).map(|_| &*EXTENSION)
}

fn wake(world: &World, pos: &BlockPos, id: BlockId, trigger: Wake) {
    if extra_blocks::wake_mask(id) & trigger as u8 == 0 {
        return;
    }
    let block = id.to_block();
    if !world.is_block_tick_scheduled(pos, block) {
        world
            .level
            .schedule_persistent_block_tick(block, *pos, 1, TickPriority::Normal);
    }
}

pub(crate) fn inventory_changed(world: &World, pos: &BlockPos, state: BlockStateId) {
    if state.as_u16() >= BlockStateId::COUNT {
        wake(world, pos, state.to_block_id(), Wake::Inventory);
    }
}

impl BlockBehaviour for Extension {
    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        let default = args.block.default_state.id;
        if args.replacing.water_source() {
            return args.block.set_waterlogged(default, true).unwrap_or(default);
        }
        default
    }

    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        if args.state_id.to_state().is_liquid() {
            args.world.schedule_fluid_tick(
                &Fluid::WATER,
                *args.position,
                Fluid::WATER.flow.tick_delay,
                TickPriority::Normal,
            );
        }
        args.state_id
    }

    fn placed(&self, args: PlacedArgs<'_>) {
        wake(args.world, args.position, args.block.id, Wake::Place);
    }

    fn on_neighbor_update(&self, args: OnNeighborUpdateArgs<'_>) {
        wake(args.world, args.position, args.block.id, Wake::Neighbor);
    }

    fn get_comparator_output(&self, args: GetComparatorOutputArgs<'_>) -> Option<u8> {
        if !args.state.has_analog_output_signal() {
            return None;
        }
        container_comparator_output(&args)
    }

    fn random_tick(&self, args: RandomTickArgs<'_>) {
        if args.state_id.to_state().has_random_ticks()
            && let Some(owner) = extra_blocks::owner_index(args.block.id)
        {
            args.world
                .twinstar_ticks
                .sample(owner, (*args.position, args.block.id));
        }
    }

    fn on_scheduled_tick(&self, args: OnScheduledTickArgs<'_>) {
        let Some(owner) = extra_blocks::owner_index(args.block.id) else {
            return;
        };
        let offered = args
            .world
            .level
            .read_chunk_sync(&args.position.chunk_position(), |chunk| {
                args.world
                    .twinstar_ticks
                    .offer(owner, chunk, (*args.position, args.block.id))
            });
        if offered == Some(false) {
            args.world.level.schedule_persistent_block_tick(
                args.state_id.to_block(),
                *args.position,
                20,
                TickPriority::Normal,
            );
        }
    }
}

pub fn schedule(world: &World, name: &str, pos: BlockPos, expected: u16, delay: u8) -> bool {
    let Some(state) = BlockStateId::registered(expected) else {
        return false;
    };
    let Some(owner) = extra_blocks::owner_index(state.to_block_id()) else {
        return false;
    };
    if delay == 0
        || extra_blocks::author_index(name) != Some(owner)
        || world.get_block_state_id_if_loaded(&pos) != Some(state)
    {
        return false;
    }
    let block = state.to_block();
    world
        .level
        .schedule_persistent_block_tick(block, pos, delay, TickPriority::Normal);
    world.is_block_tick_scheduled(&pos, block)
}

pub fn take<T>(
    world: &World,
    name: &str,
    random: bool,
    maximum: u32,
    map: impl Fn(BlockPos, u16) -> T,
) -> Vec<T> {
    let Some(owner) = extra_blocks::author_index(name) else {
        return Vec::new();
    };
    world.twinstar_ticks.take(
        owner,
        random,
        maximum,
        |pos, ticket| {
            let Some(ticket) = ticket else {
                return world.get_block_state_id_if_loaded(pos);
            };
            let (cp, local) = pos.chunk_and_chunk_relative_position();
            world.level.read_chunk_sync(&cp, |chunk| {
                if !claim(chunk, *pos, ticket) {
                    return None;
                }
                chunk
                    .section
                    .get_block_absolute_y(local.x as usize, local.y, local.z as usize)
            })?
        },
        map,
    )
}

fn drain<K, T>(
    queue: &ArrayQueue<(BlockPos, K)>,
    maximum: u32,
    resolve: impl Fn(&BlockPos, K) -> Option<BlockStateId>,
    map: impl Fn(BlockPos, u16) -> T,
) -> Vec<T> {
    let mut result = Vec::new();
    for _ in 0..(maximum as usize).min(LIMIT) {
        let Some((pos, key)) = queue.pop() else { break };
        if let Some(state) = resolve(&pos, key) {
            result.push(map(pos, state.as_u16()));
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use pumpkin_data::Block;

    fn queues() -> Queues {
        let queues = Queues::default();
        let _ = queues
            .inboxes
            .set(vec![Inbox::default(), Inbox::default()].into_boxed_slice());
        queues
    }

    #[test]
    fn random_samples_require_an_active_owner_and_a_ticking_state() {
        let queues = queues();
        let pos = BlockPos::new(1, 2, 3);
        let grass = Block::GRASS_BLOCK.default_state.id;
        let sample = (pos, Block::GRASS_BLOCK.id);
        let take = |index, random| queues.take(index, random, 4, |_, _| Some(grass), |p, s| (p, s));
        queues.sample(1, sample);
        assert!(queues.inbox(1).random.get().is_none());
        assert!(take(1, true).is_empty());
        assert!(take(1, true).is_empty());
        let subscription = queues.inbox(1).random.get().unwrap();
        assert!(subscription.get().is_none());
        assert!(queues.inbox(1).scheduled.get().is_none());
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| queues.sample(1, sample));
            }
        });
        assert_eq!(subscription.get().unwrap().len(), 4);
        assert!(take(0, true).is_empty() && take(1, false).is_empty());
        assert_eq!(take(1, true), vec![(pos, grass.as_u16()); 4]);
        assert!(queues.inbox(0).random.get().unwrap().get().is_none());
        queues.sample(1, (pos, Block::STONE.id));
        assert!(
            queues
                .take(
                    1,
                    true,
                    1,
                    |_, _| Some(Block::STONE.default_state.id),
                    |_, s| s
                )
                .is_empty()
        );
    }

    #[test]
    fn only_one_reader_can_claim_a_due_tick() {
        use std::sync::Barrier;
        let chunk = ChunkData::empty(0, 0);
        let pos = BlockPos::new(2, 0, 1);
        let block = Block::STONE.id;
        let barrier = Barrier::new(4);
        assert!(chunk.block_ticks.defer(pos, block.to_block(), 17));
        assert!(!claim(&chunk, pos, (block, 16)));
        std::thread::scope(|scope| {
            let threads = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        usize::from(claim(&chunk, pos, (block, 17)))
                    })
                })
                .collect::<Vec<_>>();
            assert_eq!(
                threads
                    .into_iter()
                    .map(|t| t.join().unwrap())
                    .sum::<usize>(),
                1
            );
        });
        assert!(chunk.is_dirty());
        assert!(chunk.block_ticks.to_vec().is_empty());
    }

    #[test]
    fn overlapping_schedules_coalesce_only_until_claim() {
        use pumpkin_world::tick::ScheduledTick;
        let pos = BlockPos::new(3, 2, 1);
        let block = &Block::GRASS_BLOCK;
        let later = ScheduledTick {
            position: pos,
            value: block,
            priority: TickPriority::Normal,
            delay: 100,
        };
        for scheduled_before_handoff in [true, false] {
            let chunk = ChunkData::empty(0, 0);
            let ticks = &chunk.block_ticks;
            if scheduled_before_handoff {
                ticks.schedule_tick(&later, 10, 1);
            }
            assert!(ticks.defer(pos, block, 5));
            assert!(!ticks.defer(pos, block, 6));
            ticks.schedule_tick(&later, 10, 2);
            assert!(ticks.is_scheduled(pos, block));
            assert!(!ticks.has_ticks() && !ticks.advance_clock(11) && !ticks.start_ticking(12));
            let saved = ticks.to_vec();
            assert_eq!(saved.len(), 1);
            assert_eq!(saved[0].delay, 1);
            assert!(ticks.claim(pos, block, 5));
            assert!(!ticks.is_scheduled(pos, block));
            assert!(ticks.to_vec().is_empty());
            ticks.schedule_tick(&later, 12, 3);
            assert!(ticks.has_ticks());
            assert_eq!(ticks.to_vec()[0].delay, 100);
            assert!(ticks.defer(pos, block, 7));
            ticks.clear_area(&pos, &BlockPos::new(4, 3, 2));
            assert!(!ticks.is_scheduled(pos, block));
            assert!(!ticks.claim(pos, block, 7));
            assert!(ticks.to_vec().is_empty());
        }
    }

    #[test]
    fn saved_notifications_survive_until_claim_and_never_cross_a_reload() {
        let queues = queues();
        let a = BlockPos::new(1, 2, 3);
        let b = BlockPos::new(2, 2, 3);
        let grass = Block::GRASS_BLOCK.default_state.id;
        let notice = |p| (p, Block::GRASS_BLOCK.id);
        let take = |chunk: &ChunkData, maximum, state| {
            queues.take(
                1,
                false,
                maximum,
                |pos, ticket| claim(chunk, *pos, ticket.unwrap()).then_some(state),
                |p, _| p,
            )
        };
        let chunk = ChunkData::empty(0, 0);
        for p in [a, b, a] {
            assert!(queues.offer(1, &chunk, notice(p)));
        }
        assert!(chunk.is_dirty());
        assert!(!chunk.block_ticks.has_ticks());
        let saved = || {
            chunk
                .block_ticks
                .to_vec()
                .iter()
                .map(|v| v.position)
                .collect::<Vec<_>>()
        };
        assert_eq!(saved(), vec![a, b]);
        chunk.mark_dirty(false);
        assert_eq!(take(&chunk, 1, grass), vec![a]);
        assert!(chunk.is_dirty());
        assert_eq!(saved(), vec![b]);
        let reload = |chunk: &ChunkData| {
            let bytes = chunk.internal_to_pump_bytes().unwrap();
            ChunkData::internal_from_pump_bytes(&bytes, a.chunk_position()).unwrap()
        };
        let reloaded = reload(&chunk);
        assert!(!reloaded.block_ticks.is_scheduled(a, &Block::GRASS_BLOCK));
        assert!(reloaded.block_ticks.is_scheduled(b, &Block::GRASS_BLOCK));
        reloaded.block_ticks.clear_area(&b, &BlockPos::new(3, 3, 4));
        assert!(queues.offer(1, &reloaded, notice(b)));
        assert!(
            reload(&reloaded)
                .block_ticks
                .is_scheduled(b, &Block::GRASS_BLOCK)
        );
        reloaded.mark_dirty(false);
        assert!(take(&reloaded, 1, grass).is_empty());
        assert!(!reloaded.is_dirty());
        assert_eq!(take(&reloaded, 1, grass), vec![b]);
        assert!(reloaded.is_dirty());
        assert!(reload(&reloaded).block_ticks.to_vec().is_empty());
        assert!(reloaded.block_ticks.to_vec().is_empty());
        assert!(queues.offer(1, &reloaded, notice(a)));
        assert!(take(&reloaded, 1, Block::STONE.default_state.id).is_empty());
        assert!(reloaded.block_ticks.to_vec().is_empty());
    }
}
