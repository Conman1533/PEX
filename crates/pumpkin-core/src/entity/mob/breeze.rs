use crate::entity::EntityBase;
use crate::entity::projectile_deflection::{ProjectileDeflection, default_deflection};
use pumpkin_data::sound::Sound;
use std::sync::{Arc, Weak};

use pumpkin_data::Block;
use pumpkin_data::attributes::Attributes;
use pumpkin_data::effect::StatusEffect;
use pumpkin_data::entity::{EntityPose, EntityType};
use pumpkin_data::sound::Sound;
use pumpkin_data::tag::{self, Taggable};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;
use pumpkin_world::clip::{ClipBlock, ClipContext, ClipFluid};
use rand::RngExt;
use rand::seq::SliceRandom;

use crate::entity::util::RandomExt;

use crate::entity::{
    Entity, EntityBase,
    ai::goal::{
        Controls, Goal, active_target::ActiveTargetGoal, look_around::RandomLookAroundGoal,
        look_at_entity::LookAtEntityGoal, swim::SwimGoal, wander_around::WanderAroundGoal,
    },
    ai::pathfinder::NavigatorGoal,
    ai::util::default_random_pos,
    mob::{Mob, MobEntity},
    projectile::{
        ThrownItemEntity,
        wind_charge::{WIND_CHARGE_GRAVITY, WindChargeEntity},
    },
};
use crate::world::natural_spawner::is_block_dangerous;

/// Vanilla `BreezeAi` constants.
const SPEED_MULTIPLIER_WHEN_SLIDING: f64 = 0.6;
const JUMP_CIRCLE_INNER_RADIUS: f64 = 4.0;
const JUMP_CIRCLE_MIDDLE_RADIUS: f64 = 8.0;
const JUMP_CIRCLE_DISTANCE_Y: f64 = 10.0;
/// `SlideToTargetSink(20, 40)`.
const SLIDE_MIN_TIMEOUT: i64 = 20;
const SLIDE_MAX_TIMEOUT: i64 = 40;
/// How long `BREEZE_SHOOT` is granted after a slide, a landing and when stuck.
const SHOOT_AFTER_SLIDE_TICKS: i64 = 60;
const SHOOT_AFTER_JUMP_TICKS: i64 = 100;
const SHOOT_WHEN_STUCK_TICKS: i64 = 60;

/// Vanilla `Shoot` constants.
const ATTACK_RANGE_MAX_SQRT: f64 = 256.0;
const UNCERTAINTY_BASE: i32 = 5;
const UNCERTAINTY_MULTIPLIER: i32 = 4;
const PROJECTILE_MOVEMENT_SCALE: f64 = 0.7;
const SHOOT_INITIAL_DELAY_TICKS: i64 = 15;
const SHOOT_RECOVER_DELAY_TICKS: i64 = 4;
const SHOOT_COOLDOWN_TICKS: i64 = 10;

/// Vanilla `LongJump` constants.
const REQUIRED_AIR_BLOCKS_ABOVE: i32 = 4;
const JUMP_COOLDOWN_TICKS: i64 = 10;
const JUMP_COOLDOWN_WHEN_HURT_TICKS: i64 = 2;
const INHALING_DURATION_TICKS: i64 = 10;
const LONG_JUMP_MAX_DURATION: i64 = 200;
const MAX_JUMP_VELOCITY_MULTIPLIER: f64 = 0.058_333_334;
const ALLOWED_ANGLES: [i32; 5] = [40, 55, 60, 75, 80];

/// Vanilla `BreezeUtil.MAX_LINE_OF_SIGHT_TEST_RANGE`.
const MAX_LINE_OF_SIGHT_TEST_RANGE: f64 = 50.0;

pub struct BreezeEntity {
    pub mob_entity: MobEntity,
}

impl BreezeEntity {
    pub fn new(entity: Entity) -> Arc<Self> {
        let mob_entity = MobEntity::new(entity);
        let breeze = Self { mob_entity };
        let mob_arc = Arc::new(breeze);
        let mob_weak: Weak<dyn Mob> = {
            let mob_arc: Arc<dyn Mob> = mob_arc.clone();
            Arc::downgrade(&mob_arc)
        };

        {
            let goal_selector = &mob_arc.mob_entity.goals_selector;

            goal_selector.add_goal(0, Box::new(SwimGoal::default()));
            goal_selector.add_goal(1, Box::new(BreezeFightGoal::default()));
            goal_selector.add_goal(5, Box::new(WanderAroundGoal::new(1.0)));
            goal_selector.add_goal(
                6,
                LookAtEntityGoal::with_default(mob_weak.clone(), &EntityType::PLAYER, 8.0),
            );
            goal_selector.add_goal(7, Box::new(RandomLookAroundGoal::default()));

            let target_selector = &mob_arc.mob_entity.target_selector;
            target_selector.add_goal(
                1,
                ActiveTargetGoal::with_default(&mob_arc.mob_entity, &EntityType::PLAYER, true),
            );
        };

        mob_arc
    }
}

impl Mob for BreezeEntity {
    fn cause_fall_damage(
        &self,
        caller: &dyn EntityBase,
        fall_distance: f64,
        damage_modifier: f32,
    ) -> bool {
        if fall_distance > 3.0 {
            caller.play_entity_sound(Sound::EntityBreezeLand, 1.0, 1.0);
        }
        self.mob_entity
            .living_entity
            .cause_fall_damage(caller, fall_distance, damage_modifier)
    }

    fn get_mob_entity(&self) -> &MobEntity {
        &self.mob_entity
    }

    fn deflection(&self, projectile: &dyn EntityBase) -> ProjectileDeflection {
        let projectile_type = projectile.get_entity().entity_type;
        if projectile_type == &EntityType::WIND_CHARGE
            || projectile_type == &EntityType::BREEZE_WIND_CHARGE
        {
            ProjectileDeflection::None
        } else if default_deflection(&self.mob_entity.living_entity.entity)
            == ProjectileDeflection::Reverse
        {
            ProjectileDeflection::Breeze
        } else {
            ProjectileDeflection::None
        }
    }
}
