use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};

use pumpkin_data::damage::DamageType;
use pumpkin_data::effect::StatusEffect;
use pumpkin_data::potion::Effect;
use pumpkin_data::sound::Sound;
use pumpkin_protocol::java::client::play::{CGameEvent, GameEvent};
use pumpkin_util::GameMode;
use pumpkin_util::math::position::BlockPos;

use crate::entity::ai::behavior::hunting;
use crate::entity::effect::add_effect_to_players_around;
use crate::entity::mob::guardian::GUARDIAN_HUNTS;
use crate::entity::mob::spawn::SpawnRuleLevel;
use crate::entity::{
    Entity, EntityBase,
    ai::goal::{
        look_around::RandomLookAroundGoal, look_at_entity::LookAtEntityGoal, swim::SwimGoal,
        wander_around::WanderAroundGoal,
    },
    mob::{Mob, MobEntity},
};

/// Vanilla `ElderGuardian.EFFECT_INTERVAL`.
const EFFECT_INTERVAL: i32 = 1200;
const EFFECT_RADIUS: f64 = 50.0;

pub struct ElderGuardianEntity {
    pub mob_entity: MobEntity,
    pub state: Arc<GuardianState>,
}

impl ElderGuardianEntity {
    pub fn new(entity: Entity) -> Arc<Self> {
        let mut mob_entity = MobEntity::new(entity);
        let state = Arc::new(GuardianState::default());
        state.init_controls(&mut mob_entity);
        // Vanilla `ElderGuardian`: `setPersistenceRequired()`.
        mob_entity
            .persistence_required
            .store(true, Ordering::Relaxed);
        let mob_arc = Arc::new(Self { mob_entity, state });
        let mob_weak: Weak<dyn Mob> = {
            let mob_arc: Arc<dyn Mob> = mob_arc.clone();
            Arc::downgrade(&mob_arc)
        };

        {
            let goal_selector = &mob_arc.mob_entity.goals_selector;

            goal_selector.add_goal(0, Box::new(SwimGoal::default()));
            goal_selector.add_goal(4, Box::new(WanderAroundGoal::new(1.0)));
            goal_selector.add_goal(
                5,
                LookAtEntityGoal::with_default(mob_weak.clone(), &EntityType::PLAYER, 8.0),
            );
            goal_selector.add_goal(6, Box::new(RandomLookAroundGoal::default()));

            let target_selector = &mob_arc.mob_entity.target_selector;
            hunting::apply(target_selector, &mob_arc.mob_entity, GUARDIAN_HUNTS);
        };

        mob_arc
    }

impl Mob for ElderGuardianEntity {
    fn get_walk_target_value_in(
        &self,
        pos: &pumpkin_util::math::position::BlockPos,
        level: &dyn SpawnRuleLevel,
    ) -> f32 {
        crate::entity::mob::guardian::guardian_walk_target_value(level, pos)
    }

    fn get_mob_entity(&self) -> &MobEntity {
        &self.mob_entity
    }

    fn check_spawn_obstruction(&self, level: &dyn SpawnRuleLevel) -> bool {
        level.world().is_unobstructed(self.get_entity())
    }

    fn custom_server_ai_step(&self, _caller: &dyn EntityBase) {
        let entity = &self.mob_entity.living_entity.entity;
        if !entity.is_alive() {
            return;
        }

        if (entity.tick_count.load(Ordering::Relaxed) + entity.entity_id) % EFFECT_INTERVAL == 0 {
            let mining_fatigue = Effect {
                effect_type: &StatusEffect::MINING_FATIGUE,
                duration: 6000,
                amplifier: 2,
                ambient: false,
                show_particles: true,
                show_icon: true,
                blend: false,
            };
            let players = add_effect_to_players_around(
                &entity.world.load(),
                Some(self),
                entity.pos.load(),
                EFFECT_RADIUS,
                &mining_fatigue,
                EFFECT_INTERVAL,
            );
            let packet = CGameEvent::new(
                GameEvent::PlayElderGuardianMobAppearance,
                if entity.is_silent() { 0.0 } else { 1.0 },
            );
            for player in players {
                player.try_send_client_packet(&packet);
            }
        }
    }
}

impl Mob for ElderGuardianEntity {
    fn get_ambient_sound(&self) -> Option<Sound> {
        Some(if self.get_entity().is_in_water() {
            Sound::EntityElderGuardianAmbient
        } else {
            Sound::EntityElderGuardianAmbientLand
        })
    }

    /// Vanilla `Guardian.getAmbientSoundInterval`.
    fn get_ambient_sound_interval(&self) -> i32 {
        160
    }

    /// Vanilla `Guardian.getMaxHeadXRot`.
    fn get_max_look_pitch_change(&self) -> f32 {
        180.0
    }

    fn movement_emission(&self) -> crate::entity::MovementEmission {
        crate::entity::MovementEmission::Events
    }

    fn get_mob_entity(&self) -> &MobEntity {
        &self.mob_entity
    }

    fn is_allowed_in_peaceful(&self) -> bool {
        false
    }

    fn before_mob_ai_step(&self) {
        self.state.ai_step(self);
    }

    fn travel_in_water(&self, caller: &dyn EntityBase, _gravity: f64, _falling: bool) {
        self.state.travel_in_water(self, caller);
    }

    fn get_walk_target_value(&self, pos: &BlockPos) -> f32 {
        GuardianState::walk_target_value(self, pos)
    }

    /// Vanilla `ElderGuardian.customServerAiStep`.
    fn custom_server_ai_step(&self, _caller: &dyn EntityBase) {
        let mob_entity = &self.mob_entity;
        let entity = &mob_entity.living_entity.entity;
        if !entity.is_alive() {
            return;
        }
        if entity
            .tick_count
            .load(Ordering::Relaxed)
            .wrapping_add(entity.entity_id)
            % EFFECT_INTERVAL
            == 0
        {
            self.curse_players_around();
        }
        if !mob_entity.has_position_target() {
            mob_entity.position_target.store(entity.block_pos.load());
            mob_entity
                .position_target_range
                .store(HOME_RADIUS, Ordering::Relaxed);
        }
    }

    fn pre_damage_with_context(
        &self,
        damage_type: DamageType,
        source: Option<&dyn EntityBase>,
        _cause: Option<&dyn EntityBase>,
    ) -> bool {
        self.state.on_hurt(self, damage_type, source);
        true
    }
}
