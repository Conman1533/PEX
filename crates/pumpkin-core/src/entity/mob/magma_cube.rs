use pumpkin_data::attributes::Attributes;
use pumpkin_data::sound::Sound;

use crate::entity::mob::cube_mob::{ContactDamage, CubeKind, CubeSounds, SizedSound};
use crate::entity::mob::slime::SLIME;

pub const MAGMA_CUBE: CubeKind = CubeKind {
    sounds: CubeSounds {
        jump: SizedSound {
            normal: Sound::EntityMagmaCubeJump,
            small: Sound::EntityMagmaCubeJump,
        },
        squish: SizedSound {
            normal: Sound::EntityMagmaCubeSquish,
            small: Sound::EntityMagmaCubeSquishSmall,
        },
        hurt: SizedSound {
            normal: Sound::EntityMagmaCubeHurt,
            small: Sound::EntityMagmaCubeHurtSmall,
        },
        death: SizedSound {
            normal: Sound::EntityMagmaCubeDeath,
            small: Sound::EntityMagmaCubeDeathSmall,
        },
    },
    size_attributes: &[
        (Attributes::ATTACK_DAMAGE, |size| f64::from(size)),
        (Attributes::ARMOR, |size| f64::from(size * 3)),
    ],
    jump_delay_multiplier: 4,
    contact_damage: ContactDamage::Always,
    // `MagmaCube.getAttackDamage` adds 2 to the attribute.
    attack_damage_bonus: 2.0,
    squish_decay: 0.9,
    jump_boost_per_size: 0.1,
    lava_jump: Some((0.22, 0.05)),
    ..SLIME
};

pub struct MagmaCubeEntity {
    pub slime: Arc<SlimeEntity>,
}

impl MagmaCubeEntity {
    pub fn new(entity: Entity) -> Arc<Self> {
        let slime = SlimeEntity::new(entity);
        let size = slime.get_size();
        {
            let mut attributes = slime
                .get_mob_entity()
                .living_entity
                .attributes
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(speed) = attributes.get_mut(&Attributes::MOVEMENT_SPEED.id) {
                speed.base_value = 0.2;
                speed.dirty.store(true, Ordering::Relaxed);
            }
            if let Some(damage) = attributes.get_mut(&Attributes::ATTACK_DAMAGE.id) {
                damage.base_value = (size + 2) as f64;
                damage.dirty.store(true, Ordering::Relaxed);
            }
            if let Some(armor) = attributes.get_mut(&Attributes::ARMOR.id) {
                armor.base_value = (size * 3) as f64;
                armor.dirty.store(true, Ordering::Relaxed);
            }
        }
        Arc::new(Self { slime })
    }
}

impl CustomSound for MagmaCubeEntity {
    fn death_sound(&self) -> Option<Sound> {
        let size = self.slime.get_size();
        Some(if size == 1 {
            Sound::EntityMagmaCubeDeathSmall
        } else {
            Sound::EntityMagmaCubeDeath
        })
    }
    fn hurt_sound(&self) -> Option<Sound> {
        let size = self.slime.get_size();
        Some(if size == 1 {
            Sound::EntityMagmaCubeHurtSmall
        } else {
            Sound::EntityMagmaCubeHurt
        })
    }
}

impl Mob for MagmaCubeEntity {
    fn get_light_level_dependent_magic_value(&self) -> f32 {
        1.0
    }

    fn is_monster_class(&self) -> bool {
        false
    }

    fn xp_reward(&self) -> u32 {
        self.slime.xp_reward()
    }

    fn get_mob_entity(&self) -> &MobEntity {
        self.slime.get_mob_entity()
    }

    fn mob_passenger_attachment_point(
        &self,
        passenger: &dyn crate::entity::EntityBase,
        index: usize,
    ) -> Option<pumpkin_util::math::vector3::Vector3<f64>> {
        self.slime.mob_passenger_attachment_point(passenger, index)
    }

    fn mob_metadata(&self) -> Option<crate::entity::mob::MobMetadata> {
        self.slime.mob_metadata()
    }

    fn mob_tick(&self, caller: &dyn EntityBase) {
        self.slime.mob_tick(caller);
    }

    fn post_tick(&self) {
        self.slime.post_tick();
    }

    fn mob_receives_player_touch(&self) -> bool {
        true
    }

    fn mob_player_collision(&self, player: &Arc<crate::entity::player::Player>) {
        self.slime.deal_damage(player);
    }
}
