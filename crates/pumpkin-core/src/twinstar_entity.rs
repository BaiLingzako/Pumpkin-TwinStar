use crate::{
    entity::{
        Entity,
        mob::{Mob, MobEntity},
    },
    net::java::JavaClient,
};
use pumpkin_data::entity::EntityType;
use pumpkin_nbt::{NbtCompound, tag::NbtTag};
use pumpkin_protocol::java::client::play::CCustomPayload;
use pumpkin_util::math::vector2::Vector2;
use pumpkin_world::chunk::ChunkData;
use std::sync::Arc;

pub(crate) struct RegisteredMob(pub MobEntity);

impl Mob for RegisteredMob {
    fn get_mob_entity(&self) -> &MobEntity {
        &self.0
    }
}

const CHANNEL: &str = "twinstar:entity_state";
const MAX_BODY: usize = 32_767;

fn frame(entity: &Entity, revision: i64, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(28 + data.len());
    out.extend_from_slice(&entity.entity_id.to_be_bytes());
    out.extend_from_slice(entity.entity_uuid.as_bytes());
    out.extend_from_slice(&revision.to_be_bytes());
    out.extend_from_slice(data);
    out
}

fn read(entity: &Entity) -> Option<(i64, Vec<u8>)> {
    let custom = entity
        .custom_data
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let state = custom.get_compound(CHANNEL)?;
    let revision = state.get_long("revision")?;
    let bytes = state.get_byte_array("bytes")?;
    if revision <= 0 || bytes.len() > MAX_BODY {
        return None;
    }
    Some((revision, bytes.iter().map(|&v| v as u8).collect()))
}

pub(crate) fn initial(entity: &Entity, client: &JavaClient, send: &mut dyn FnMut(bytes::Bytes)) {
    if let Some((revision, bytes)) = read(entity) {
        let body = frame(entity, revision, &bytes);
        if let Ok(packet) = client.serialize_packet(&CCustomPayload::new(CHANNEL, &body)) {
            send(packet);
        }
    }
}

pub fn get(entity: &Entity) -> Option<Vec<u8>> {
    if usize::from(entity.entity_type.id) < EntityType::ALL.len() {
        return None;
    }
    read(entity).map(|(_, data)| data)
}

pub fn set(entity: &Entity, data: &[u8]) -> bool {
    if data.len() > MAX_BODY
        || usize::from(entity.entity_type.id) < EntityType::ALL.len()
        || entity.is_removed()
    {
        return false;
    }
    let revision = {
        let Ok(mut custom) = entity.custom_data.try_lock() else {
            return false;
        };
        let old = custom.get_compound(CHANNEL);
        let previous = old.and_then(|c| c.get_long("revision")).unwrap_or_default();
        if previous > 0
            && old
                .and_then(|c| c.get_byte_array("bytes"))
                .is_some_and(|b| b.iter().map(|&v| v as u8).eq(data.iter().copied()))
        {
            return true;
        }
        let Some(revision) = previous.max(0).checked_add(1) else {
            return false;
        };
        let mut tag = NbtCompound::new();
        tag.put_long("revision", revision);
        tag.put(
            "bytes",
            NbtTag::ByteArray(data.iter().map(|&v| v as i8).collect()),
        );
        custom
            .child_tags
            .insert(CHANNEL.into(), NbtTag::Compound(tag));
        revision
    };
    let world = entity.world.load();
    if let Some(tracked) = world.entity_tracker.get_tracked_entity(entity.entity_id)
        && std::ptr::eq(tracked.entity.get_entity(), entity)
        && tracked.has_viewers()
    {
        let body = frame(entity, revision, data);
        tracked.send_to_tracking_players(&CCustomPayload::new(CHANNEL, &body), &world);
    }
    true
}

fn accepts_payload(channel: &str, data: &[u8]) -> bool {
    data.len() <= MAX_BODY
        && channel
            .split_once(':')
            .is_some_and(|(ns, _)| super::valid_id(ns) && super::valid_key(ns, channel))
}

#[test]
fn transient_payloads_respect_channels_and_wire_limits() {
    assert!(accepts_payload("author:events/a", &vec![0; MAX_BODY]));
    assert!(!accepts_payload("author:events/a", &vec![0; MAX_BODY + 1]));
    for key in [CHANNEL, "minecraft:brand", "bad", "author:../events"] {
        assert!(!accepts_payload(key, &[]));
    }
}

pub fn broadcast_chunk(
    world: &crate::world::World,
    chunk: &Arc<ChunkData>,
    channel: &str,
    data: &[u8],
) -> bool {
    let pos = Vector2::new(chunk.x, chunk.z);
    if !accepts_payload(channel, data)
        || !world
            .level
            .loaded_chunks
            .get(&pos)
            .is_some_and(|live| Arc::ptr_eq(live.value(), chunk))
    {
        return false;
    }
    world.broadcast_to_chunk(pos, &CCustomPayload::new(channel, data));
    true
}

pub fn broadcast(entity: &Entity, channel: &str, data: &[u8]) -> bool {
    if entity.is_removed() || !accepts_payload(channel, data) {
        return false;
    }
    let world = entity.world.load();
    let Some(tracked) = world.entity_tracker.get_tracked_entity(entity.entity_id) else {
        return false;
    };
    if !std::ptr::eq(tracked.entity.get_entity(), entity) {
        return false;
    }
    tracked.send_to_tracking_players_and_self(&CCustomPayload::new(channel, data), &world);
    true
}
