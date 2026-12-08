#[allow(clippy::wildcard_imports)]
use super::*;
use pumpkin_data::entity::EntityPose;
use pumpkin_protocol::bedrock::server::player_auth_input::{InputMode, InteractionModel};
use pumpkin_protocol::java::server::play::SPlayerInput;
use pumpkin_util::math::vector2::Vector2;
use pumpkin_util::math::vector3::Vector3;

use crate::entity::player::ClientMove;

impl BedrockClient {
    pub fn handle_player_auth_input(
        &self,
        player: &Arc<Player>,
        packet: SPlayerAuthInput,
        server: &Arc<Server>,
    ) {
        if player.living_entity.dead.load(Ordering::Relaxed)
            || player.living_entity.health.load() <= 0.0
        {
            return;
        }
        if self.await_teleport(player, &packet) {
            // Stale poses before a respawn teleport must not count as client motion.
            player.get_entity().movement.store(Vector3::default());
            return;
        }
        if !player.has_client_loaded() {
            return;
        }

        let entity = player.get_entity();
        let flags = &packet.input_data;
        // Like Geyser: the motion this tick started with was downward. Landing can already
        // have cleared the end delta (gliding into the ground).
        let on_ground = flags.get(InputData::VerticalCollision as usize)
            && self.client_delta.load().y < 0.0
            && !entity.has_vehicle();
        let horizontal_collision = flags.get(InputData::HorizontalCollision as usize);

        self.store_input_state(&packet);

        let sneaking = sneaking_from_auth(player, flags);
        let was_sneaking = entity.is_sneaking();
        player.apply_client_input(server, java_input_from_auth(&packet, sneaking));
        if entity.is_sneaking() != was_sneaking {
            player.update_bedrock_shield_sneaking();
        }

        let started_sprint = flags.get(InputData::StartSprinting as usize);
        let stopped_sprint = flags.get(InputData::StopSprinting as usize);
        if started_sprint && !stopped_sprint {
            player.apply_sprint_input(server, true);
        } else if stopped_sprint && !started_sprint {
            player.apply_sprint_input(server, false);
        }

        if flags.get(InputData::StartSwimming as usize) {
            entity.set_swimming(true);
            player.update_player_pose();
        } else if flags.get(InputData::StopSwimming as usize) {
            entity.set_swimming(false);
            player.update_player_pose();
        }

        if flags.get(InputData::StartCrawling as usize) {
            entity.set_pose(EntityPose::Swimming);
        } else if flags.get(InputData::StopCrawling as usize) {
            player.update_player_pose();
        }

        if flags.get(InputData::StartSpinAttack as usize) {
            entity.set_pose(EntityPose::SpinAttack);
        } else if flags.get(InputData::StopSpinAttack as usize) {
            player.update_player_pose();
        }

        if flags.get(InputData::StartFlying as usize) {
            player.apply_flight_input(server, true);
        } else if flags.get(InputData::StopFlying as usize) {
            player.apply_flight_input(server, false);
        }

        // Bedrock can stop in the same input it started, then it never glided.
        if flags.get(InputData::StartGliding as usize)
            && !flags.get(InputData::StopGliding as usize)
        {
            Self::start_gliding(player, server);
        } else if flags.get(InputData::StopGliding as usize) {
            Self::stop_gliding(player, on_ground);
        }

        let new_pos = player.feet_from_bedrock_pos(packet.position.to_f64());
        player.apply_client_move(
            server,
            ClientMove {
                position: Some(new_pos),
                yaw: Some(packet.yaw),
                pitch: Some(packet.pitch),
                head_yaw: Some(packet.head_yaw),
                on_ground,
                horizontal_collision,
            },
        );

        if let Some(vehicle) = entity.get_vehicle() {
            vehicle.set_paddle_state(
                flags.get(InputData::PaddlingLeft as usize),
                flags.get(InputData::PaddlingRight as usize),
            );
        }

        // Inventory moves can ride inside the input packet, like the standalone request
        if let Some(request) = packet.item_stack_request {
            self.handle_item_stack_request(
                player,
                pumpkin_protocol::bedrock::server::item_stack_request::SItemStackRequest {
                    requests: vec![request],
                },
            );
        }

        // Java clients send their held movement keys in `PlayerInput`; minecarts and other
        // server-driven vehicles read them from here.
        player
            .last_input
            .store(Self::java_input_bits(input_data), Ordering::Relaxed);

        if entity.has_vehicle() {
            let paddling_left = input_data.get(InputData::PaddlingLeft as usize);
            let paddling_right = input_data.get(InputData::PaddlingRight as usize);
            let vehicle = entity
                .vehicle
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            if let Some(vehicle) = vehicle {
                vehicle.set_paddle_state(paddling_left, paddling_right);
                Self::steer_vehicle(player, &vehicle, &packet, new_pos.sub(&old_pos));
                let jumping = input_data.get(InputData::Jumping as usize)
                    || input_data.get(InputData::JumpDown as usize);
                self.charge_riding_jump(player, &vehicle, jumping);
            }
        } else {
            self.riding_jump_ticks.store(-1, Ordering::Relaxed);
        }

        if let Some(block_actions) = packet.block_actions {
            for action in &block_actions {
                self.handle_player_block_action(player, server, action);
            }
        }
    }

    /// The Java `PlayerInput` bits for the keys a Bedrock client reports held.
    fn java_input_bits(input_data: &pumpkin_protocol::codec::bitset::Bitset<66>) -> i8 {
        use pumpkin_protocol::java::server::play::SPlayerInput;
        let held = |flag: InputData| input_data.get(flag as usize);
        let mut bits = 0;
        for (flags, bit) in [
            (
                [InputData::Up, InputData::UpLeft, InputData::UpRight],
                SPlayerInput::FORWARD,
            ),
            (
                [InputData::Down, InputData::DownLeft, InputData::DownRight],
                SPlayerInput::BACKWARD,
            ),
            (
                [InputData::Left, InputData::UpLeft, InputData::DownLeft],
                SPlayerInput::LEFT,
            ),
            (
                [InputData::Right, InputData::UpRight, InputData::DownRight],
                SPlayerInput::RIGHT,
            ),
        ] {
            if flags.into_iter().any(held) {
                bits |= bit;
            }
        }
        for (flag, bit) in [
            (InputData::Jumping, SPlayerInput::JUMP),
            (InputData::Sneaking, SPlayerInput::SNEAK),
            (InputData::Sprinting, SPlayerInput::SPRINT),
        ] {
            if held(flag) {
                bits |= bit;
            }
        }
        bits
    }

    /// A Bedrock driver moves its vehicle itself and says so with `ClientPredictedVehicle`, as a
    /// Java driver does with `MoveVehicle`: the vehicle follows the rider's move and takes the
    /// rotation the client predicted. Only the passenger in control moves it.
    fn steer_vehicle(
        player: &Arc<Player>,
        vehicle: &Arc<dyn EntityBase>,
        packet: &SPlayerAuthInput,
        movement: pumpkin_util::math::vector3::Vector3<f64>,
    ) {
        let vehicle_entity = vehicle.get_entity();
        let predicted = packet
            .vehicle_unique_id
            .as_ref()
            .is_some_and(|id| id.0 == i64::from(vehicle_entity.entity_id));
        // Mobs decide who steers them (a saddle, a carrot on a stick); other vehicles take the
        // first passenger, as vanilla's boats and minecarts do.
        let controller = vehicle.get_controlling_passenger().or_else(|| {
            if vehicle.get_living_entity().is_some() {
                return None;
            }
            vehicle_entity
                .passengers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .first()
                .cloned()
        });
        let in_control =
            controller.is_some_and(|rider| rider.get_entity().entity_id == player.entity_id());
        if !predicted || !in_control {
            return;
        }
        if movement.length_squared() > 0.0 {
            vehicle_entity.set_pos(vehicle_entity.pos.load().add(&movement));
        }
        if let Some(rotation) = packet.vehicle_rotation {
            // Pitch, then yaw, as in `AddActor`.
            vehicle_entity.set_rotation(rotation.y, rotation.x);
        }
    }

    /// A Java client charges its mount's jump while the key is held and sends
    /// `START_RIDING_JUMP` with the power when it is let go (vanilla `LocalPlayer.aiStep`). A
    /// Bedrock client charges its own jump bar but tells the server nothing about it, so the
    /// server counts the held ticks the same way and lets the mount play its part on release.
    fn charge_riding_jump(
        &self,
        player: &Arc<Player>,
        vehicle: &Arc<dyn EntityBase>,
        jumping: bool,
    ) {
        let in_control = vehicle
            .get_controlling_passenger()
            .is_some_and(|rider| rider.get_entity().entity_id == player.entity_id());
        let Some(mob) = vehicle.get_mob().filter(|_| in_control) else {
            self.riding_jump_ticks.store(-1, Ordering::Relaxed);
            return;
        };
        let held = self.riding_jump_ticks.load(Ordering::Relaxed);
        if jumping {
            self.riding_jump_ticks
                .store(if held < 0 { 0 } else { held + 1 }, Ordering::Relaxed);
        } else if held >= 0 {
            self.riding_jump_ticks.store(-1, Ordering::Relaxed);
            let power = crate::entity::mob::riding_jump_power(held);
            if power > 0 && mob.can_rider_jump() {
                mob.handle_start_jump(power);
            }
        }
    }

    /// What a Java player's move does besides moving: statistics, game events (footstep
    /// vibrations), ending an elytra flight on landing, and resetting the idle timer.
    fn apply_movement_effects(
        player: &Arc<Player>,
        movement: pumpkin_util::math::vector3::Vector3<f64>,
        on_ground: bool,
    ) {
        let entity = player.get_entity();
        let cm = (movement.length() * 100.0) as i32;
        if cm > 0 {
            player.increment_stat(
                pumpkin_data::statistic::StatisticCategory::Custom,
                player.get_movement_statistic() as i32,
                cm,
            );
        }
        if movement.length_squared() < 64.0 {
            entity.emit_movement_events(player.as_ref(), movement);
        }
        if on_ground && entity.is_fall_flying() {
            entity.set_fall_flying(false);
        }
        if movement.length_squared() > 1.0E-5 {
            player.update_last_action_time();
        }
    }
}

impl BedrockClient {
    /// The Bedrock client glides straight out of creative flight, which vanilla `canGlide`
    /// forbids, so flight ends first and comes back if the glide is refused.
    pub(super) fn start_gliding(player: &Arc<Player>, server: &Arc<Server>) {
        if player.get_entity().is_fall_flying() {
            return;
        }
        let was_flying = player.is_flying();
        let set_flying = |flying: bool| {
            player
                .abilities
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .flying = flying;
        };
        if was_flying {
            set_flying(false);
        }
        if !player.try_to_start_fall_flying(server) {
            if was_flying {
                set_flying(true);
            }
            player.get_entity().stop_fall_flying();
        }
        if was_flying {
            player.send_abilities_update();
        }
    }

    /// Java cannot cancel elytra in mid-air, landing / `canGlide` already stops it.
    /// A rejected stop resends GLIDING true, as `StopGliding` expects an answer either way.
    pub(super) fn stop_gliding(player: &Arc<Player>, on_ground: bool) {
        let entity = player.get_entity();
        if !entity.is_fall_flying() {
            return;
        }
        let stop = (on_ground || !player.can_glide()) && player.glide_stop_allowed();
        entity.set_fall_flying(!stop);
    }

    /// Client state at this input, which push motions build on.
    fn store_input_state(&self, packet: &SPlayerAuthInput) {
        self.input_tick.store(packet.tick.0, Ordering::Relaxed);
        // Client predicted end-of-tick velocity. Knockback is an absolute `SetActorMotion`.
        // later entity pushes layer on this delta once that motion is no longer in flight.
        self.client_delta.store(packet.delta.to_f64());
    }

    /// Inputs are ignored until the client reaches a pending teleport, so stale
    /// positions (e.g. the death spot before a respawn) never count as movement or a fall.
    /// Returns true while still waiting.
    fn await_teleport(&self, player: &Arc<Player>, packet: &SPlayerAuthInput) -> bool {
        const TELEPORT_ERROR: f32 = 0.1;
        const RESEND_INPUTS: u32 = 20;

        let mut awaiting = player
            .awaiting_teleport
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if awaiting.is_none() {
            return false;
        }
        // The f32 position actually sent, a f64 target can sit between two f32 values.
        let target = self.teleport_sent_pos.load();
        let position = packet.position;
        if (position.x - target.x).abs() < TELEPORT_ERROR
            && (position.y - target.y).abs() < TELEPORT_ERROR
            && (position.z - target.z).abs() < TELEPORT_ERROR
        {
            *awaiting = None;
            drop(awaiting);
            // Bedrock sends no `PlayerLoaded` after a respawn, reaching the spawn stands in
            player.set_client_loaded(true);
            // Vanilla `handleAcceptTeleportPacket` -> `getChunkSource().move(player)`
            chunker::update_position(player);
        } else if self
            .teleport_unconfirmed_inputs
            .fetch_add(1, Ordering::Relaxed)
            + 1
            >= RESEND_INPUTS
        {
            drop(awaiting);
            player.send_bedrock_teleport(self);
        }
        true
    }
}

fn sneaking_from_auth(
    player: &Player,
    flags: &pumpkin_protocol::codec::bitset::Bitset<66>,
) -> bool {
    if player.is_flying() {
        return flags.get(InputData::Descend as usize) || flags.get(InputData::SneakDown as usize);
    }
    // Stop wins when both edges arrive on the same tick.
    if flags.get(InputData::StopSneaking as usize) {
        false
    } else if flags.get(InputData::StartSneaking as usize) {
        true
    } else {
        player.get_entity().is_sneaking()
    }
}

fn java_input_from_auth(packet: &SPlayerAuthInput, sneaking: bool) -> i8 {
    let flags = &packet.input_data;
    let mouse = packet.input_mode.0 == InputMode::Mouse as u32;
    let classic_touch = packet.input_mode.0 == InputMode::Touch as u32
        && packet.interaction_model.0 == InteractionModel::Classic as i32;
    let (up, down, left, right) = if mouse || classic_touch {
        digital_move(flags, classic_touch)
    } else {
        analog_move(packet.analog_move)
    };

    let mut input = 0i8;
    if up {
        input |= SPlayerInput::FORWARD;
    }
    if down {
        input |= SPlayerInput::BACKWARD;
    }
    if left {
        input |= SPlayerInput::LEFT;
    }
    if right {
        input |= SPlayerInput::RIGHT;
    }
    if flags.get(InputData::JumpCurrentRaw as usize)
        || flags.get(InputData::JumpDown as usize)
        || flags.get(InputData::AutoJumpingInWater as usize)
    {
        input |= SPlayerInput::JUMP;
    }
    if sneaking {
        input |= SPlayerInput::SNEAK;
    }
    if flags.get(InputData::SprintDown as usize) {
        input |= SPlayerInput::SPRINT;
    }
    input
}

fn digital_move(
    flags: &pumpkin_protocol::codec::bitset::Bitset<66>,
    classic_touch: bool,
) -> (bool, bool, bool, bool) {
    let mut up = flags.get(InputData::Up as usize);
    let mut down = flags.get(InputData::Down as usize);
    let mut left = flags.get(InputData::Left as usize);
    let mut right = flags.get(InputData::Right as usize);
    if classic_touch {
        if flags.get(InputData::UpLeft as usize) {
            up = true;
            left = true;
        }
        if flags.get(InputData::UpRight as usize) {
            up = true;
            right = true;
        }
        if flags.get(InputData::DownLeft as usize) {
            down = true;
            left = true;
        }
        if flags.get(InputData::DownRight as usize) {
            down = true;
            right = true;
        }
    }
    (up, down, left, right)
}

fn analog_move(analog: Vector2<f32>) -> (bool, bool, bool, bool) {
    (
        analog.y > 0.0,
        analog.y < 0.0,
        analog.x > 0.0,
        analog.x < 0.0,
    )
}
