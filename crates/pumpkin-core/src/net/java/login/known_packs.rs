#[allow(clippy::wildcard_imports)]
use super::*;
use pumpkin_protocol::java::client::config::CPluginMessage;
use tokio::time::{Duration, Instant};

impl PendingConnection {
    /// Registries and tags are sent in the 26.3 format; for older clients the multiversion
    /// plugin rewrites them in `JavaConnectionPacketSentEvent`.
    pub async fn handle_known_packs(&mut self, server: &Server) {
        if crate::twinstar::plan().is_none() {
            return self.send_registries(server).await;
        }
        if self.version.load() != CURRENT_MC_VERSION {
            self.reject_twinstar("requires the server's exact Java version").await;
            return;
        }
        let nonce = rand::random::<u64>();
        let mut hello = [1; 9];
        hello[1..].copy_from_slice(&nonce.to_be_bytes());
        self.twinstar = Some((nonce, Instant::now() + Duration::from_secs(15)));
        self.send_packet_now(&CPluginMessage::new("minecraft:register", b"twinstar:reply")).await;
        self.send_packet_now(&CPluginMessage::new("twinstar:hello", &hello)).await;
    }

    pub(crate) async fn answer_twinstar(&mut self, server: &Server, payload: &[u8]) {
        let Some((nonce, deadline)) = self.twinstar.take() else {
            self.reject_twinstar("unexpected reply").await;
            return;
        };
        if !(10..=30009).contains(&payload.len())
            || payload[0] != 1
            || payload[1..9] != nonce.to_be_bytes()
            || Instant::now() >= deadline
        {
            self.reject_twinstar("invalid or late reply").await;
            return;
        }
        let mut query = Vec::with_capacity(payload.len() - 8);
        query.push(b'C');
        query.extend_from_slice(&payload[9..]);
        let check = server.plugin_manager.send_message("pumpkin", "twinstar", &query);
        let reason = match tokio::time::timeout_at(deadline, check).await {
            Ok(Ok(Ok(response))) if response == b"ok/1" => return self.send_registries(server).await,
            Ok(Ok(Err(reason))) => reason,
            _ => "platform unavailable".into(),
        };
        self.reject_twinstar(&reason).await;
    }

    pub(crate) async fn reject_twinstar(&mut self, reason: &str) {
        tracing::info!(client = %self.id, reason = ?reason, "TwinStar configuration refused");
        self.kick(TextComponent::text(format!("TwinStar: {reason}"))).await;
    }

    async fn send_registries(&mut self, server: &Server) {
        let (synced, tags) = server.synced_registries_and_tags();
        for reg in &synced {
            self.send_packet_now(&CRegistryData::new(&reg.registry_id, &reg.registry_entries))
                .await;
        }
        self.send_packet_now(&CUpdateTags::new(&tags)).await;
        self.finish_config_sent = true;
        self.send_packet_now(&CFinishConfig).await;
    }
}
