use crate::entity::projectile::owner::ProjectileOwner;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use crossbeam::atomic::AtomicCell;

use crate::entity::experience_orb::ExperienceOrbEntity;
use crate::entity::item::ItemEntity;
use crate::entity::projectile::{
    ProjectileHit, get_hit_result_on_move_vector, hit_target_or_deflect_self,
};
use crate::world::loot::{LootContextParameters, LootTableHandle, generate_loot_from_handle};
use crate::{
    entity::{Entity, EntityBase, living::LivingEntity, player::Player},
    server::Server,
};
use pumpkin_data::Block;
use pumpkin_data::attributes::Attributes;
use pumpkin_data::entity::{EntityStatus, EntityType};
use pumpkin_data::fluid::Fluid;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::particle::Particle;
use pumpkin_data::sound::{Sound, SoundCategory};
use pumpkin_data::tag::Taggable;
use pumpkin_protocol::bedrock::server::ActorEventID;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::clip::ClipBlock;
use rand::RngExt;

pub struct FishingBobberEntity {
    pub entity: Entity,
    pub owner: ProjectileOwner,
    pub hooked_entity_id: AtomicI32,
    pub in_ground: AtomicBool,
    pub has_hit: AtomicBool,
    pub wait_countdown: AtomicI32,
    pub bite_countdown: AtomicI32,
    pub hook_countdown: AtomicI32,
    pub fish_angle: AtomicCell<f32>,
    pub luck_bonus: i32,
    pub wait_time_reduction_ticks: i32,
}

impl FishingBobberEntity {
    const INERTIA: f64 = 0.92;
    const GRAVITY: f64 = 0.03;

    /// Creates a bobber owned by `owner`, thrown along the given `yaw` and `pitch`.
    pub fn new(
        entity: Entity,
        owner: &Player,
        yaw: f32,
        pitch: f32,
        luck_bonus: i32,
        wait_time_reduction_ticks: i32,
    ) -> Self {
        let owner_id = owner.living_entity.entity.entity_id;
        let owner_entity = &owner.living_entity.entity;

    pub fn new_with_rod(entity: Entity, owner: &Player, time_reduction: i32) -> Self {
        let mut owner_pos = owner.living_entity.entity.pos.load();
        owner_pos.y += owner.living_entity.entity.get_eye_height() - 0.1;
        entity.set_pos(owner_pos);

        let owner_pos = owner_entity.pos.load();
        // Move the whole entity, so the bounding box follows the eye position; writing `pos`
        // directly leaves the box behind and the next move resolves against the wrong place.
        entity.set_pos(Vector3::new(
            owner_pos.x + origin.x,
            owner_pos.y + owner_entity.get_eye_height(),
            owner_pos.z + origin.z,
        ));
        entity.update_last_pos();
        // Vanilla derives the hook's rotation from its launch movement, not the player's look.
        entity.set_rotation(
            (velocity.x.atan2(velocity.z) as f32).to_degrees(),
            (velocity.y.atan2(velocity.horizontal_length()) as f32).to_degrees(),
        );
        // Vanilla `FishingHook.getAddEntityPacket` sends the owner id as the spawn data,
        // which the client needs to render the line.
        entity.data.store(owner_id, Ordering::Relaxed);
        entity.velocity.store(velocity);

        let luck_bonus = luck_bonus.max(0);
        let wait_time_reduction_ticks = wait_time_reduction_ticks.max(0);
        // Vanilla `FishingBobberEntity.catchingFish` rolls `100..=600` minus the lure speed.
        let wait_countdown = rand::random_range(100..=600) - wait_time_reduction_ticks;

        Self {
            entity,
            owner: ProjectileOwner::new(Some(&owner.living_entity.entity)),
            hooked_entity_id: AtomicI32::new(0),
            in_ground: AtomicBool::new(false),
            has_hit: AtomicBool::new(false),
            wait_countdown: AtomicI32::new(wait_ticks),
            bite_countdown: AtomicI32::new(0),
            hook_countdown: AtomicI32::new(0),
            fish_angle: AtomicCell::new(0.0),
            luck_bonus,
            wait_time_reduction_ticks,
        }
    }

    /// Matches vanilla `FishingBobberEntity.use(ItemStack usedItem)`.
    #[expect(clippy::too_many_lines)]
    pub fn reel_in(&self, player: &Player, used_item: &ItemStack, hand: Hand) -> i32 {
        // Vanilla `FishingHook.retrieve`: a hook whose owner stopped fishing yields nothing.
        if self.should_stop_fishing(player) {
            return 0;
        }

        let world = self.entity.world.load();
        let mut damage = 0;

        if let HookState::HookedIn(hooked_id) = self.state.load()
            && let Some(hooked) = world.get_entity_by_id(hooked_id)
        {
            // Bukkit `PlayerFishEvent`: reeling in a hooked entity is the `CAUGHT_ENTITY` outcome.
            if self
                .fire_fish_event(
                    &world,
                    PlayerFishState::CaughtEntity,
                    Some(&*hooked),
                    hand,
                    0,
                )
                .is_none()
            {
                return 0;
            }

            let player_pos = player.get_entity().pos.load();
            let bobber_pos = self.entity.pos.load();
            let delta = player_pos - bobber_pos;
            let motion = delta * 0.1;
            hooked.get_entity().add_velocity(motion);
            world.send_entity_status(
                &self.entity,
                EntityStatus::FishingRodReelIn,
                ActorEventID::FishhookHookTime,
            );
            dmg = if hooked.get_entity().entity_type == &EntityType::ITEM {
                3
            } else {
                5
            };
        } else if self.bite_countdown.load(Ordering::Relaxed) > 0 {
            let bobber_pos = self.entity.pos.load();
            let player_luck = player.living_entity.get_attribute_value(&Attributes::LUCK) as f32;
            let total_luck = self.luck_bonus as f32 + player_luck;

            let params = LootContextParameters {
                tool: Some(used_item.clone()),
                position: Some(bobber_pos),
                this_entity: Some(self),
                world: Some(&world),
                luck: total_luck,
                ..Default::default()
            };

            let items = world
                .get_loot_table("gameplay/fishing")
                .map_or_else(Vec::new, |table| {
                    let seed = rand::random::<i64>();
                    table.generate_loot_with_context(seed, &params)
                });

            // Fallback while the shared loot engine can't resolve the nested
            // `gameplay/fishing` subtables.
            let loot = if items.is_empty() {
                vec![ItemStack::new(1, &Item::COD)]
            } else {
                items
            };

            for item_stack in loot {
                let player_pos = player.position();
                let delta = player_pos - bobber_pos;
                let dist_sq = delta.length_squared();
                let velocity = Vector3::new(
                    delta.x * 0.1,
                    delta.y * 0.1 + dist_sq.sqrt().sqrt() * 0.08,
                    delta.z * 0.1,
                );

                let entity = Entity::new(world.clone(), bobber_pos, &EntityType::ITEM);

                // Bukkit `PlayerFishEvent`: each caught item is a `CAUGHT_FISH` outcome.
                let Some(xp) = self.fire_fish_event(
                    &world,
                    PlayerFishState::CaughtFish,
                    Some(&entity as &dyn EntityBase),
                    hand,
                    rand::random_range(1..=6),
                ) else {
                    continue;
                };

                let mut item_event =
                    crate::plugin::api::events::entity::item_spawn::ItemSpawnEvent::new(
                        entity.entity_id,
                        bobber_pos,
                        item_stack.item.registry_key.to_string(),
                    );
                if let Some(server) = world.server.upgrade() {
                    server
                        .plugin_manager
                        .fire_blocking(&server, &mut item_event);
                }
                if !item_event.cancelled {
                    let item_entity = Arc::new(ItemEntity::new_with_velocity(
                        entity,
                        item_stack.clone(),
                        velocity,
                        0,
                    ));
                    world.spawn_entity(item_entity);
                }

                let mut xp_pos = player_pos;
                xp_pos.y += 0.5;
                xp_pos.z += 0.5;
                ExperienceOrbEntity::spawn(&world, xp_pos, xp.max(0) as u32);

                if item_stack.item.has_tag(&tag::Item::MINECRAFT_FISHES) {
                    player.increment_stat(
                        pumpkin_data::statistic::StatisticCategory::Custom,
                        pumpkin_data::statistic::CustomStatistic::FishCaught as i32,
                        1,
                    );
                }

                player.trigger_advancement(
                    crate::entity::player::advancement::trigger::AdvancementTrigger::FishedItem {
                        item_id: format!("minecraft:{}", item_stack.item.registry_key),
                    },
                );
            }

            damage = 1;
        }

        if self.entity.on_ground.load(Ordering::Relaxed) {
            damage = 2;
        }

        damage
    }

    pub fn process_tick(&self, caller: &dyn EntityBase, server: &Server) {
        let entity = self.get_entity();
        let world = entity.world.load();
        self.owner.tick(entity);

        // Vanilla `FishingBobberEntity.tick`: drop the hook once the owner stops fishing.
        let Some(owner) = world.get_entity_by_id(self.owner_id) else {
            entity.remove();
            return;
        };
        if entity.age.fetch_add(1, Ordering::Relaxed) == 0 {
            world.game_event(
                pumpkin_data::game_event::GameEvent::ProjectileShoot,
                entity.pos.load(),
                crate::world::vibration::GameEventContext::of(Some(owner.clone()), None),
            );
        }
        self.update_left_owner(&world, &*owner, entity.velocity.load());
        let Some(player) = owner.cast_any().downcast_ref::<Player>() else {
            entity.remove();
            return;
        };
        if self.should_stop_fishing(player) {
            self.discard(player);
            return;
        }

        // Vanilla `FishingHook.tick`: a grounded hook despawns after 1200 ticks, but only returns
        // then. Until it expires the fluid and state checks below still run, so water placed
        // around a resting hook can start it bobbing.
        if entity.on_ground.load(Ordering::Relaxed) {
            let life = self.life.fetch_add(1, Ordering::Relaxed) + 1;
            if life >= 1200 {
                self.discard(player);
                return;
            }
        } else {
            self.life.store(0, Ordering::Relaxed);
        }

        let block_pos = entity.block_pos.load();
        let (fluid, fluid_state) = world.get_fluid_and_fluid_state(&block_pos);
        let water_height = if fluid.matches_type(&Fluid::WATER) {
            f64::from(world.get_fluid_height(&block_pos, fluid, &fluid_state))
        } else {
            0.0
        };
        let in_water = water_height > 0.0;

        let mut velocity = entity.velocity.load();

        let mut state = self.state.load();
        match state {
            HookState::HookedIn(hooked_id) => {
                if let Some(hooked) = world.get_entity_by_id(hooked_id)
                    && !hooked.get_entity().is_removed()
                    && can_interact_with_level(&*hooked)
                    && hooked.get_entity().world.load().dimension
                        == self.entity.world.load().dimension
                {
                    let mut hooked_pos = hooked.get_entity().pos.load();
                    hooked_pos.y += f64::from(hooked.get_entity().height()) * 0.8;
                    entity.set_pos(hooked_pos);
                } else {
                    self.set_hooked_entity(None);
                }
                return;
            }
            // Vanilla `FishingBobberEntity.tick`: entering water turns the flying
            // bobber into a bobbing one and kills most of its momentum.
            HookState::Flying if in_water => {
                entity
                    .velocity
                    .store(velocity * Vector3::new(0.3, 0.2, 0.3));
                self.state.store(HookState::Bobbing {
                    out_of_water_time: 0,
                });
                return;
            }
            HookState::Bobbing { out_of_water_time } => {
                velocity = bob_velocity(
                    velocity,
                    start_pos.y,
                    block_pos.0.y,
                    water_height,
                    rand::random::<f64>(),
                );

                if in_water {
                    // Vanilla `FishingBobberEntity.tick`: a biting bobber is pulled down every tick.
                    if self.bite_countdown.load(Ordering::Relaxed) > 0 {
                        let mut synced = self.synced_random(&world);
                        velocity.y -= 0.1 * f64::from(synced.next_f32() * synced.next_f32());
                    }
                    self.catching_fish(
                        &world,
                        &block_pos,
                        &mut velocity,
                        crate::item::hand_holding(player, &Item::FISHING_ROD),
                    );
                    state = HookState::Bobbing {
                        out_of_water_time: out_of_water_time.saturating_sub(1),
                    };
                } else {
                    state = HookState::Bobbing {
                        out_of_water_time: out_of_water_time
                            .saturating_add(1)
                            .min(HookState::MAX_OUT_OF_WATER_TIME),
                    };
                }
            }
            HookState::Flying => {}
        }
        self.state.store(state);

        // Vanilla `FishingHook.tick`: gravity out of water while airborne. A hooked bobber
        // returned above, which covers vanilla's `hookedIn == null` term.
        if !fluid.matches_type(&Fluid::WATER) && !entity.on_ground.load(Ordering::Relaxed) {
            velocity.y -= Self::GRAVITY;
        }

        // Vanilla `FishingHook.checkCollision`: ray-cast the movement and hook the nearest entity.
        if matches!(state, HookState::Flying) {
            self.check_collision(&world, &*owner, caller, start_pos, &mut velocity);
        }

        // Hits are checked along the path first, then the move handles block collision.
        let hit = get_hit_result_on_move_vector(
            caller,
            |other| {
                (other.can_be_hit_by_projectile() && self.owner.can_hit(&world, other.get_entity()))
                    || (other.get_entity().is_alive()
                        && other.get_entity().entity_type == &EntityType::ITEM)
            },
            ClipBlock::Collider,
        );
        if let Some(hit) = hit {
            hit_target_or_deflect_self(caller, hit, server);
        }
        if self.hooked_entity_id.load(Ordering::Relaxed) != 0 {
            return;
        }

        entity.move_entity(caller, entity.velocity.load());
        if entity.on_ground.load(Ordering::Relaxed)
            || entity.horizontal_collision.load(Ordering::Relaxed)
        {
            self.in_ground.store(true, Ordering::Relaxed);
            entity.velocity.store(Vector3::new(0.0, 0.0, 0.0));
        }

        if let Some(id) = hooked {
            self.set_hooked_entity(Some(id));
            let hit_pos = start_pos + (*velocity * closest_t);
            world.game_event(
                pumpkin_data::game_event::GameEvent::ProjectileLand,
                hit_pos,
                crate::world::vibration::GameEventContext::of(
                    crate::world::vibration::entity_handle(world, caller),
                    None,
                ),
            );
            // Clear the momentum so if the hooked entity is removed the hook doesn't carry on moving.
            *velocity = Vector3::new(0.0, 0.0, 0.0);
        } else if hit_block {
            // Vanilla `FishingHook.onHitBlock`: stop the hook at the block face instead of carrying
            // its tangential motion to the edge.
            *velocity = *velocity * closest_t;
            let hit_pos = start_pos + *velocity;
            let target_pos = BlockPos::floored_v(hit_pos);
            world.game_event(
                pumpkin_data::game_event::GameEvent::ProjectileLand,
                target_pos.to_centered_f64(),
                crate::world::vibration::GameEventContext::of(
                    crate::world::vibration::entity_handle(world, caller),
                    Some(world.get_block_state_id(&target_pos)),
                ),
            );
        }
    }

    fn set_hooked_entity(&self, hooked: &Entity) {
        self.hooked_entity_id
            .store(hooked.entity_id, Ordering::Relaxed);
        self.entity.set_synced_data(
            pumpkin_data::tracked_data::fishing_bobber::HOOKED_ENTITY,
            hooked.entity_id + 1,
        );
    }
}

impl EntityBase for FishingBobberEntity {
    fn should_bounce_on_world_border(&self) -> bool {
        true
    }

    fn get_projectile_owner(&self) -> Option<&ProjectileOwner> {
        Some(&self.owner)
    }

    fn entity_bedrock_spawn_metadata(
        &self,
    ) -> Option<pumpkin_protocol::bedrock::client::set_actor_data::SyncedActorDataList> {
        let mut meta =
            pumpkin_protocol::bedrock::client::set_actor_data::SyncedActorDataList::new();
        meta.set(
            pumpkin_protocol::bedrock::client::set_actor_data::entity_data_key::OWNER,
            pumpkin_protocol::bedrock::client::set_actor_data::MetadataValue::Int64(i64::from(
                self.owner
                    .get(&self.entity.world.load())
                    .map_or(0, |owner| owner.get_entity().entity_id),
            )),
        );
        Some(meta)
    }

    fn entity_bedrock_spawn_metadata(
        &self,
    ) -> Option<pumpkin_protocol::bedrock::client::set_actor_data::SyncedActorDataList> {
        let mut meta =
            pumpkin_protocol::bedrock::client::set_actor_data::SyncedActorDataList::new();
        meta.set(
            pumpkin_protocol::bedrock::client::set_actor_data::entity_data_key::OWNER,
            pumpkin_protocol::bedrock::client::set_actor_data::MetadataValue::Int64(i64::from(
                self.owner_id,
            )),
        );
        Some(meta)
    }

    fn get_entity(&self) -> &Entity {
        &self.entity
    }

    fn get_living_entity(&self) -> Option<&LivingEntity> {
        None
    }

    fn cast_any(&self) -> &dyn std::any::Any {
        self
    }
    fn on_hit(&self, hit: ProjectileHit) {
        self.has_hit.store(true, Ordering::Relaxed);
        match hit {
            ProjectileHit::Entity { entity, .. } => self.set_hooked_entity(entity.get_entity()),
            ProjectileHit::Block { hit_pos, .. } => {
                let entity = &self.entity;
                let distance = (hit_pos - entity.pos.load()).length();
                let velocity = entity.velocity.load().normalize() * distance;
                entity.velocity.store(velocity);
            }
        }
    }

    fn tick(&self, caller: &dyn EntityBase, server: &Server) {
        self.process_tick(caller, server);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::test_world;

    /// `World::players` is `Vec<Arc<Player>>`, and the test harness has no way to build a
    /// `Player` (`Player::new` needs a live server and connection stack), so the tests below
    /// stand in with player-type `Entity` values filed like other entities. `get_all_at_box`
    /// queries players the same way; the real list is covered by the in-game check.
    fn add_entities(world: &World, entities: Vec<Arc<dyn EntityBase>>) {
        world.entities.store(Arc::new(entities));
    }

    fn bobber_for(
        world: &Arc<World>,
        position: Vector3<f64>,
        owner: &Entity,
    ) -> FishingBobberEntity {
        FishingBobberEntity {
            entity: Entity::new(world.clone(), position, &EntityType::FISHING_BOBBER),
            owner_id: owner.entity_id,
            owner_uuid: owner.entity_uuid,
            state: AtomicCell::new(HookState::Flying),
            left_owner: AtomicBool::new(false),
            life: AtomicI32::new(0),
            wait_countdown: AtomicI32::new(0),
            bite_countdown: AtomicI32::new(0),
            hook_countdown: AtomicI32::new(0),
            fish_angle: AtomicCell::new(0.0),
            luck_bonus: 0,
            wait_time_reduction_ticks: 0,
        }
    }

    #[test]
    fn bob_settles_at_the_water_surface() {
        let block_y = 62;
        let water_height = 0.9;
        let surface = f64::from(block_y) + water_height;

        // From above and below the surface the bobber must converge instead of rising
        // out of the water and falling back in.
        for start in [surface + 2.0, surface - 1.0] {
            let mut y = start;
            let mut velocity = Vector3::new(0.0, 0.0, 0.0);
            for _ in 0..200 {
                // Mirror `process_tick`: move with the velocity, then damp it.
                velocity = bob_velocity(velocity, y, block_y, water_height, 0.5);
                y += velocity.y;
                velocity = velocity * FishingBobberEntity::INERTIA;
                assert!(
                    y - surface < 2.1,
                    "bobber rose {:.3} above the surface from {start}",
                    y - surface
                );
            }
            assert!(
                (y - surface).abs() < 0.2,
                "bobber settled at {y}, expected the surface at {surface}"
            );
        }
    }

    #[test]
    fn throw_uses_the_look_direction() {
        // Due +Z at the default rotation, spawned 0.3 blocks in front of the eye.
        let (origin, forward) = throw_setup(0.0, 0.0, Vector3::new(0.5, 0.5, 0.5));
        assert!((origin.z - 0.3).abs() < 1e-9 && origin.x.abs() < 1e-9);
        assert!(
            forward.x.abs() < 1e-9 && (forward.z - 1.1).abs() < 1e-9 && forward.y.abs() < 1e-9,
            "expected due +Z at 1.1, got {forward:?}"
        );

        // Looking east throws east and offsets the origin to -X.
        let (origin, east) = throw_setup(90.0, 0.0, Vector3::new(0.5, 0.5, 0.5));
        assert!((origin.x + 0.3).abs() < 1e-9 && origin.z.abs() < 1e-9);
        assert!(
            (east.x + 1.1).abs() < 1e-9 && east.z.abs() < 1e-9,
            "expected due -X at 1.1, got {east:?}"
        );
    }

    #[test]
    fn throw_clamps_steep_pitch() {
        let (_, down) = throw_setup(0.0, 90.0, Vector3::new(0.0, 0.0, 0.0));
        assert!(down.y < 0.0 && down.z > 0.0);
        assert!(
            (down.y / down.z + 5.0).abs() < 1e-9,
            "expected the -Y clamp, got {down:?}"
        );

        let (_, up) = throw_setup(0.0, -90.0, Vector3::new(0.0, 0.0, 0.0));
        assert!(up.y > 0.0 && up.z > 0.0);
        assert!(
            (up.y / up.z - 5.0).abs() < 1e-9,
            "expected the +Y clamp, got {up:?}"
        );
    }

    #[test]
    fn throw_scales_each_axis_independently() {
        // A yaw/pitch where every base component is non-zero, so a per-axis scale is visible.
        let (yaw, pitch) = (45.0, 30.0);
        let (_, uniform) = throw_setup(yaw, pitch, Vector3::new(0.0, 0.0, 0.0));
        let (_, varied) = throw_setup(yaw, pitch, Vector3::new(0.1, 0.2, 0.3));

        // Vanilla multiplies each axis by its own `0.6 / dist + triangle` value; a single shared
        // scale would leave these ratios equal.
        let ratio_x = varied.x / uniform.x;
        let ratio_y = varied.y / uniform.y;
        let ratio_z = varied.z / uniform.z;
        assert!((ratio_x - ratio_y).abs() > 1e-6);
        assert!((ratio_y - ratio_z).abs() > 1e-6);
        assert!((ratio_x - ratio_z).abs() > 1e-6);
    }

    #[tokio::test]
    async fn hook_does_not_target_the_owner_at_spawn() {
        let world = test_world();
        let owner = Arc::new(Entity::new(
            world.clone(),
            Vector3::new(0.0, 64.0, 0.0),
            &EntityType::PLAYER,
        ));
        add_entities(&world, vec![owner.clone() as Arc<dyn EntityBase>]);

        // The hook leaves the eye 0.3 blocks in front and is thrown back over the owner.
        let bobber = bobber_for(&world, Vector3::new(0.0, 65.62, -0.3), &owner);
        let mut velocity = Vector3::new(0.0, 0.0, 0.6);
        bobber.update_left_owner(&world, owner.as_ref(), velocity);
        assert!(
            !bobber.left_owner.load(Ordering::Relaxed),
            "the owner is still within the hook's spawn box"
        );

        bobber.check_collision(
            &world,
            owner.as_ref(),
            &bobber,
            bobber.entity.pos.load(),
            &mut velocity,
        );
        assert_eq!(bobber.state.load(), HookState::Flying);
    }

    #[tokio::test]
    async fn hook_targets_another_player_in_the_ray() {
        let world = test_world();
        let owner = Arc::new(Entity::new(
            world.clone(),
            Vector3::new(0.0, 64.0, -4.0),
            &EntityType::PLAYER,
        ));
        let other = Arc::new(Entity::new(
            world.clone(),
            Vector3::new(0.0, 64.0, 1.0),
            &EntityType::PLAYER,
        ));
        add_entities(
            &world,
            vec![
                owner.clone() as Arc<dyn EntityBase>,
                other.clone() as Arc<dyn EntityBase>,
            ],
        );

        let bobber = bobber_for(&world, Vector3::new(0.0, 65.62, 0.0), &owner);
        let mut velocity = Vector3::new(0.0, 0.0, 1.0);
        bobber.check_collision(
            &world,
            owner.as_ref(),
            &bobber,
            bobber.entity.pos.load(),
            &mut velocity,
        );
        assert_eq!(bobber.state.load(), HookState::HookedIn(other.entity_id));
    }

    /// `process_tick` hands this velocity to `move_entity`, which stores it back on the hook, so
    /// hooking has to clear the throw motion before the move or the hook keeps flying once the
    /// hooked entity is removed.
    #[tokio::test]
    async fn hook_then_detach_does_not_resume_the_flight() {
        let world = test_world();
        let owner = Arc::new(Entity::new(
            world.clone(),
            Vector3::new(0.0, 64.0, -4.0),
            &EntityType::PLAYER,
        ));
        let hooked = Arc::new(Entity::new(
            world.clone(),
            Vector3::new(0.0, 64.0, 1.0),
            &EntityType::PLAYER,
        ));
        add_entities(
            &world,
            vec![
                owner.clone() as Arc<dyn EntityBase>,
                hooked.clone() as Arc<dyn EntityBase>,
            ],
        );

        let bobber = bobber_for(&world, Vector3::new(0.0, 65.62, 0.0), &owner);
        let mut velocity = Vector3::new(0.0, 0.0, 1.0);
        bobber.check_collision(
            &world,
            owner.as_ref(),
            &bobber,
            bobber.entity.pos.load(),
            &mut velocity,
        );
        assert_eq!(bobber.state.load(), HookState::HookedIn(hooked.entity_id));

        bobber.entity.move_entity(&bobber, velocity);
        assert_eq!(
            bobber.entity.velocity.load(),
            Vector3::new(0.0, 0.0, 0.0),
            "the hook kept the throw motion after hooking"
        );

        // The hooked entity is gone, so the next tick detaches the hook.
        bobber.set_hooked_entity(None);
        assert_eq!(bobber.state.load(), HookState::Flying);
        assert_eq!(
            bobber.entity.velocity.load(),
            Vector3::new(0.0, 0.0, 0.0),
            "the detached hook resumed its old flight"
        );
    }
}
