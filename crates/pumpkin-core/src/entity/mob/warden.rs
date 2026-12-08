use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicI32, Ordering},
};

use pumpkin_data::BlockState;
use pumpkin_data::{
    attributes::Attributes,
    damage::DamageType,
    effect::StatusEffect,
    entity::{EntityPose, EntityStatus, EntityType},
    game_event::GameEvent,
    particle::Particle,
    potion::Effect,
    sound::{Sound, SoundCategory},
    tag::{self, Tag},
};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;

use crate::entity::effect::add_effect_to_players_around;
use crate::entity::mob::spawn::SpawnRuleLevel;
use crate::entity::{
    Entity, EntityBase,
    ai::goal::{
        Controls, Goal, active_target::ActiveTargetGoal, look_around::RandomLookAroundGoal,
        look_at_entity::LookAtEntityGoal, melee_attack::MeleeAttackGoal, swim::SwimGoal,
        wander_around::WanderAroundGoal,
    },
    mob::{Mob, MobEntity},
};
use crate::plugin::api::events::entity::warden_anger_change::WardenAngerChangeEvent;
use crate::world::{
    World,
    vibration::{self, GameEventContext, VibrationData, VibrationUser},
};

const EMERGE_DURATION: i32 = 134;
const DARKNESS_DISPLAY_LIMIT: i32 = 200;
const DARKNESS_DURATION: i32 = 260;
const DARKNESS_RADIUS: f64 = 20.0;
const DARKNESS_INTERVAL: i32 = 120;

pub struct WardenEntity {
    pub mob_entity: MobEntity,
    /// Ticks left in the roar; vanilla `Roar` runs before every fight.
    roar_ticks: AtomicI32,
    roar_target: Mutex<Option<Arc<dyn EntityBase>>>,
    /// Ticks left while charging a sonic boom.
    sonic_ticks: AtomicI32,
    sonic_cooldown: AtomicI32,
    /// Ticks left in a sniff (vanilla `Sniffing`).
    sniff_ticks: AtomicI32,
    sniff_cooldown: AtomicI32,
    emerge_ticks: Arc<AtomicI32>,
    pub vibration: Mutex<VibrationData>,
    pub anger: Mutex<AngerManagement>,
    pub vibration_cooldown: AtomicI32,
    pub recent_projectile_ticks: AtomicI32,
    disturbance_pos: Arc<Mutex<Option<(BlockPos, i32)>>>,
}

struct EmergeGoal {
    emerge_ticks: Arc<AtomicI32>,
}

impl Goal for EmergeGoal {
    fn can_start(&mut self, _mob: &dyn Mob) -> bool {
        self.emerge_ticks.load(Ordering::Relaxed) > 0
    }

    fn start(&mut self, mob: &dyn Mob) {
        mob.get_mob_entity().steered().navigator().stop();
    }

    fn stop(&mut self, mob: &dyn Mob) {
        let entity = &mob.get_mob_entity().living_entity.entity;
        if entity.pose.load() == EntityPose::Emerging {
            entity.set_pose(EntityPose::Standing);
        }
    }

    fn tick(&mut self, _mob: &dyn Mob) {
        self.emerge_ticks.fetch_sub(1, Ordering::Relaxed);
    }

    fn should_run_every_tick(&self) -> bool {
        true
    }

    fn can_stop(&self) -> bool {
        false
    }

    fn controls(&self) -> Controls {
        Controls::MOVE | Controls::LOOK | Controls::JUMP | Controls::TARGET
    }
}

struct InvestigateGoal {
    disturbance_pos: Arc<Mutex<Option<(BlockPos, i32)>>>,
    current_target: Option<BlockPos>,
}

impl Goal for InvestigateGoal {
    fn can_start(&mut self, mob: &dyn Mob) -> bool {
        if mob.get_mob_entity().get_target().is_some() {
            return false;
        }
        let guard = self
            .disturbance_pos
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((pos, ticks)) = *guard
            && ticks > 0
        {
            self.current_target = Some(pos);
            true
        } else {
            false
        }
    }

    fn should_continue(&mut self, mob: &dyn Mob) -> bool {
        if mob.get_mob_entity().get_target().is_some() || mob.is_navigator_idle() {
            return false;
        }
        self.disturbance_pos
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some_and(|(_, ticks)| ticks > 0)
    }

    fn start(&mut self, mob: &dyn Mob) {
        if let Some(target) = self.current_target {
            let pos = mob.get_entity().pos.load();
            mob.get_mob_entity()
                .steered()
                .navigator()
                .set_progress(NavigatorGoal::new(
                    pos,
                    target.to_centered_f64(),
                    INVESTIGATE_SPEED,
                ));
        }
    }

    fn stop(&mut self, mob: &dyn Mob) {
        self.current_target = None;
        mob.get_mob_entity().steered().navigator().stop();
    }

    fn controls(&self) -> Controls {
        Controls::MOVE
    }
}

impl WardenEntity {
    pub fn new(entity: Entity) -> Arc<Self> {
        let mob_entity = MobEntity::new(entity);
        let emerge_ticks = Arc::new(AtomicI32::new(0));
        let disturbance_pos = Arc::new(Mutex::new(None));
        let warden = Self {
            mob_entity,
            emerge_ticks: emerge_ticks.clone(),
            roar_ticks: AtomicI32::new(0),
            roar_target: Mutex::new(None),
            sonic_ticks: AtomicI32::new(0),
            sonic_cooldown: AtomicI32::new(0),
            sniff_ticks: AtomicI32::new(0),
            sniff_cooldown: AtomicI32::new(0),
            vibration: Mutex::new(VibrationData::new()),
            anger: Mutex::new(AngerManagement::new()),
            vibration_cooldown: AtomicI32::new(0),
            recent_projectile_ticks: AtomicI32::new(0),
            disturbance_pos: disturbance_pos.clone(),
        };
        let mob_arc = Arc::new(warden);
        let mob_weak: Weak<dyn Mob> = {
            let mob_arc: Arc<dyn Mob> = mob_arc.clone();
            Arc::downgrade(&mob_arc)
        };

        {
            let goal_selector = &mob_arc.mob_entity.goals_selector;

            goal_selector.add_goal(0, Box::new(EmergeGoal { emerge_ticks }));
            goal_selector.add_goal(0, Box::new(SwimGoal::default()));
            goal_selector.add_goal(2, Box::new(MeleeAttackGoal::new(1.2, true)));
            goal_selector.add_goal(
                3,
                Box::new(InvestigateGoal {
                    disturbance_pos,
                    current_target: None,
                }),
            );
            goal_selector.add_goal(5, Box::new(WanderAroundGoal::new(0.5)));
            goal_selector.add_goal(
                6,
                LookAtEntityGoal::with_default(mob_weak, &EntityType::PLAYER, 8.0),
            );
            goal_selector.add_goal(7, Box::new(RandomLookAroundGoal::default()));
        };

        mob_arc
    }

    pub fn emerge(&self) {
        let entity = &self.mob_entity.living_entity.entity;
        entity.set_pose(EntityPose::Emerging);
        self.emerge_ticks.store(EMERGE_DURATION, Ordering::Relaxed);
        entity.world.load().play_sound_fine(
            Sound::EntityWardenAgitated,
            SoundCategory::Hostile,
            &entity.pos.load(),
            5.0,
            1.0,
        );
    }

    pub fn apply_darkness_around(
        world: &World,
        position: Vector3<f64>,
        source: Option<&dyn EntityBase>,
        radius: f64,
    ) {
        let darkness = Effect {
            effect_type: &StatusEffect::DARKNESS,
            duration: DARKNESS_DURATION,
            amplifier: 0,
            ambient: false,
            show_particles: false,
            show_icon: false,
            blend: false,
        };
        add_effect_to_players_around(
            world,
            source,
            position,
            radius,
            &darkness,
            DARKNESS_DISPLAY_LIMIT,
        );
    }
}

impl VibrationUser for WardenEntity {
    fn vibration_data(&self) -> &Mutex<VibrationData> {
        &self.vibration
    }

    fn listener_radius(&self) -> i32 {
        16
    }

    fn listener_pos(&self) -> Vector3<f64> {
        self.get_entity().get_eye_pos()
    }

    fn listener_entity(&self) -> Option<(i32, f32)> {
        let entity = self.get_entity();
        Some((entity.entity_id, entity.get_eye_height() as f32))
    }

    fn listenable_events(&self) -> &'static Tag {
        &tag::GameEvent::MINECRAFT_WARDEN_CAN_LISTEN
    }

    fn can_receive_vibration(
        &self,
        _world: &World,
        _origin: &BlockPos,
        _event: GameEvent,
        context: &GameEventContext,
    ) -> bool {
        if self.mob_entity.is_no_ai()
            || !self.get_entity().is_alive()
            || self.mob_entity.living_entity.dead.load(Ordering::Relaxed)
            || self.vibration_cooldown.load(Ordering::Relaxed) > 0
            || self.is_digging_or_emerging()
        {
            return false;
        }
        context.source.as_ref().is_none_or(|source| {
            source.get_living_entity().is_none() || self.can_target_entity(source.as_ref())
        })
    }

    fn on_receive_vibration(
        &self,
        world: &Arc<World>,
        origin: &BlockPos,
        _event: GameEvent,
        source: Option<&Arc<dyn EntityBase>>,
        projectile_owner: Option<&Arc<dyn EntityBase>>,
        _distance: f32,
    ) {
        if !self.get_entity().is_alive()
            || self.mob_entity.living_entity.dead.load(Ordering::Relaxed)
        {
            return;
        }
        self.vibration_cooldown
            .store(VIBRATION_COOLDOWN_TICKS, Ordering::Relaxed);
        let entity = self.get_entity();
        world.send_entity_status(entity, EntityStatus::TendrilsShiver, ActorEventID::None);
        world.play_sound_fine(
            Sound::EntityWardenTendrilClicks,
            SoundCategory::Hostile,
            &entity.pos.load(),
            5.0,
            1.0,
        );

        let mut suspicious_pos = *origin;
        if let Some(owner) = projectile_owner {
            if entity
                .pos
                .load()
                .squared_distance_to_vec(&owner.get_entity().pos.load())
                < PROJECTILE_MAX_ANGER_DIST_SQ
            {
                if self.recent_projectile_ticks.load(Ordering::Relaxed) > 0 {
                    if self.can_target_entity(owner.as_ref()) {
                        suspicious_pos = owner.get_entity().block_pos.load();
                    }
                    self.increase_anger_at(Some(owner), DEFAULT_ANGER_INCREMENT, true);
                } else {
                    self.increase_anger_at(Some(owner), PROJECTILE_INITIAL_ANGER_INCREMENT, true);
                }
            }
            self.recent_projectile_ticks
                .store(RECENT_PROJECTILE_EXPIRY_TICKS, Ordering::Relaxed);
        } else {
            self.increase_anger_at(source, DEFAULT_ANGER_INCREMENT, true);
        }

        if !self.get_anger_level().is_angry() {
            let active = self
                .anger
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .active_entity(world, self);
            let matches_active = projectile_owner.is_some()
                || active.as_ref().is_none_or(|a| {
                    source.is_some_and(|s| a.get_entity().entity_id == s.get_entity().entity_id)
                });
            if matches_active {
                self.set_disturbance_location(suspicious_pos);
            }
        }
    }
}

impl Mob for WardenEntity {
    fn get_walk_target_value_in(
        &self,
        _pos: &pumpkin_util::math::position::BlockPos,
        _level: &dyn SpawnRuleLevel,
    ) -> f32 {
        0.0
    }

    fn mob_is_pushable(&self) -> bool {
        let pose = self.mob_entity.living_entity.entity.pose.load();
        pose != EntityPose::Digging
            && pose != EntityPose::Emerging
            && self.mob_entity.living_entity.is_pushable()
    }

    fn mob_play_step_sound(&self, _pos: &BlockPos, _state: &BlockState) {
        self.play_entity_sound(Sound::EntityWardenStep, 10.0, 1.0);
    }

    fn get_mob_entity(&self) -> &MobEntity {
        &self.mob_entity
    }

    fn custom_server_ai_step(&self, _caller: &dyn EntityBase) {
        let entity = &self.mob_entity.living_entity.entity;
        if (entity.tick_count.load(Ordering::Relaxed) + entity.entity_id) % DARKNESS_INTERVAL == 0 {
            Self::apply_darkness_around(
                &entity.world.load(),
                entity.pos.load(),
                Some(self),
                DARKNESS_RADIUS,
            );
        }
    }

    fn check_spawn_obstruction(&self, level: &dyn SpawnRuleLevel) -> bool {
        let entity = &self.mob_entity.living_entity.entity;
        let bounding_box = entity.bounding_box.load();
        !level.contains_any_liquid(bounding_box)
            && level.world().is_unobstructed(entity)
            && level.is_space_empty(bounding_box)
    }

    fn on_damage(&self, _damage_type: DamageType, source: Option<&dyn EntityBase>) {
        if self.mob_entity.is_no_ai() || self.is_digging_or_emerging() {
            return;
        }
        let Some(attacker) = source else {
            return;
        };
        let world = self.get_entity().world.load();
        let attacker_arc = vibration::entity_handle(&world, attacker);
        self.increase_anger_at(
            attacker_arc.as_ref(),
            AngerLevel::ANGRY_THRESHOLD + 20,
            false,
        );
        // Vanilla `Warden.hurtServer`: hit directly with nobody to fight, it turns on the attacker
        // at once, without roaring.
        if self.mob_entity.get_target().is_none()
            && let Some(attacker) = attacker_arc.filter(|attacker| {
                attacker.get_living_entity().is_some() && self.can_target_entity(attacker.as_ref())
            })
        {
            self.set_attack_target(attacker);
        }
    }

    fn mob_tick(&self, _caller: &dyn EntityBase) {
        let entity = self.get_entity();
        let world = entity.world.load_full();

        let vc = self.vibration_cooldown.load(Ordering::Relaxed);
        if vc > 0 {
            self.vibration_cooldown.store(vc - 1, Ordering::Relaxed);
        }
        let rp = self.recent_projectile_ticks.load(Ordering::Relaxed);
        if rp > 0 {
            self.recent_projectile_ticks
                .store(rp - 1, Ordering::Relaxed);
        }
        {
            let mut dist = self
                .disturbance_pos
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((_, ref mut ticks)) = *dist {
                *ticks -= 1;
                if *ticks <= 0 {
                    *dist = None;
                }
            }
        }

        vibration::tick(self, &world);

        let tick_count = entity.tick_count.load(Ordering::Relaxed);
        if (tick_count + entity.entity_id) % 120 == 0 {
            Self::apply_darkness_around(&world, entity.pos.load(), DARKNESS_AURA_RADIUS);
        }
        if tick_count % 20 == 0 {
            self.anger
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .tick(&world, self);
            self.sync_client_anger_level();
        }

        self.tick_roar();
        if self.get_anger_level().is_angry() {
            let target = self.mob_entity.get_target();
            if target
                .as_ref()
                .is_some_and(|t| !self.can_target_entity(t.as_ref()))
            {
                self.mob_entity.set_target(None);
            }
            // Vanilla `SetRoarTarget`: no fight starts without a roar first.
            if self.mob_entity.get_target().is_none()
                && !self.is_roaring()
                && !self.is_digging_or_emerging()
            {
                let next_target = self
                    .anger
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .active_entity(&world, self);
                if let Some(next_target) = next_target {
                    self.start_roar(&next_target);
                }
            }
        } else if self.mob_entity.get_target().is_some() {
            self.mob_entity.set_target(None);
        }
        self.tick_sniffing(&world);
        self.tick_sonic_boom(&world);
    }

    fn mob_init_data_tracker(&self) {
        self.sync_client_anger_level();
    }

    /// Roaring and sniffing warden stand still, as no vanilla movement runs in those activities.
    fn is_mob_immobile(&self) -> bool {
        self.mob_entity.living_entity.is_dead_or_dying()
            || self.is_roaring()
            || self.sniff_ticks.load(Ordering::Relaxed) > 0
    }

    fn melee_attack_interval(&self) -> i32 {
        MELEE_ATTACK_COOLDOWN
    }

    fn can_melee_attack(&self) -> bool {
        self.sonic_ticks.load(Ordering::Relaxed) == 0 && !self.is_roaring()
    }

    /// Vanilla `Warden.doHurtTarget`.
    fn before_melee_attack(&self, _target: &dyn EntityBase) {
        let entity = self.get_entity();
        let world = entity.world.load();
        world.send_entity_status(
            entity,
            EntityStatus::StartAttacking,
            ActorEventID::StartAttacking,
        );
        let mut rng = self.get_random();
        let pitch = (rng.random::<f32>() - rng.random::<f32>()) * 0.2 + 1.0;
        world.play_sound_fine(
            Sound::EntityWardenAttackImpact,
            SoundCategory::Hostile,
            &entity.pos.load(),
            10.0,
            pitch,
        );
        self.sonic_cooldown
            .store(SONIC_BOOM_COOLDOWN, Ordering::Relaxed);
    }

    fn mob_write_nbt(&self, nbt: &mut NbtCompound) {
        if let Ok(anger) = self.anger.lock() {
            nbt.put_compound("anger", anger.to_nbt());
        }
        if let Ok(vibration) = self.vibration.lock() {
            vibration.write_nbt(nbt);
        }
    }

    fn mob_read_nbt(&self, nbt: &NbtCompound) {
        if let Some(anger_nbt) = nbt.get_compound("anger")
            && let Ok(mut anger) = self.anger.lock()
        {
            *anger = AngerManagement::from_nbt(anger_nbt);
        }
        self.sync_client_anger_level();
        if let Ok(mut vibration) = self.vibration.lock() {
            *vibration = VibrationData::read_nbt(nbt);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anger_management_sorts_angry_and_players_first_and_round_trips_nbt() {
        let mut mgr = AngerManagement::new();
        let mob_uuid = Uuid::from_u128(1);
        let player_uuid = Uuid::from_u128(2);
        let angry_mob_uuid = Uuid::from_u128(3);

        mgr.increase_anger(mob_uuid, false, 50);
        mgr.increase_anger(player_uuid, true, 40);
        assert_eq!(mgr.suspects[0].uuid, player_uuid);

        mgr.increase_anger(angry_mob_uuid, false, 90);
        assert_eq!(mgr.suspects[0].uuid, angry_mob_uuid);
        assert_eq!(mgr.active_anger(None), 90);
        assert_eq!(
            AngerLevel::by_anger(mgr.active_anger(None)),
            AngerLevel::Angry
        );

        let nbt = mgr.to_nbt();
        let restored = AngerManagement::from_nbt(&nbt);
        assert_eq!(restored.get_anger(angry_mob_uuid), 90);
        assert_eq!(restored.get_anger(mob_uuid), 50);
        assert_eq!(restored.get_anger(player_uuid), 40);
    }
}
