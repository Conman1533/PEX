#[allow(clippy::wildcard_imports)]
use super::*;
use crate::entity::player::ClientMove;

/// Ticks without a confirmation after which vanilla `updateAwaitingTeleport` sends the teleport
/// again.
const AWAITING_TELEPORT_RESEND_TICKS: i32 = 20;

impl JavaClient {
    pub fn handle_position(
        &self,
        player: &Arc<Player>,
        server: &Arc<Server>,
        packet: &SPlayerPosition,
    ) {
        if !player.has_client_loaded() {
            return;
        }
        // A movement packet was received this tick — tracked for SClientTickEnd zeroing.
        self.received_movement_this_tick
            .store(true, Ordering::Relaxed);
        player.apply_client_move(
            server,
            ClientMove {
                position: Some(packet.position),
                yaw: None,
                pitch: None,
                head_yaw: None,
                on_ground: packet.collision & FLAG_ON_GROUND != 0,
                horizontal_collision: packet.collision & FLAG_HORIZONTAL_COLLISION != 0,
            },
        );
    }

    pub fn handle_position_rotation(
        &self,
        player: &Arc<Player>,
        server: &Arc<Server>,
        packet: &SPlayerPositionRotation,
    ) {
        if !player.has_client_loaded() {
            return;
        }
        self.received_movement_this_tick
            .store(true, Ordering::Relaxed);
        player.apply_client_move(
            server,
            ClientMove {
                position: Some(packet.position),
                yaw: Some(packet.yaw),
                pitch: Some(packet.pitch),
                head_yaw: Some(packet.yaw),
                on_ground: packet.collision & FLAG_ON_GROUND != 0,
                horizontal_collision: packet.collision & FLAG_HORIZONTAL_COLLISION != 0,
            },
        );
    }

    /// Vanilla `updateAwaitingTeleport`: whether the client still has to confirm the last
    /// teleport. Sends it again when the client keeps moving without confirming it.
    pub(super) fn update_awaiting_teleport(&self, player: &Player) -> bool {
        let tick = player.tick_counter.load(Ordering::Relaxed);
        let resend = {
            let mut awaiting = player
                .awaiting_teleport
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(position) = awaiting.position else {
                awaiting.time = tick;
                return false;
            };
            (tick.wrapping_sub(awaiting.time) > AWAITING_TELEPORT_RESEND_TICKS).then_some(position)
        };
        if let Some(position) = resend {
            let entity = player.get_entity();
            self.teleport(
                player,
                position,
                entity.yaw.load(),
                entity.pitch.load(),
                Vec::new(),
            );
        }
        true
    }
}
