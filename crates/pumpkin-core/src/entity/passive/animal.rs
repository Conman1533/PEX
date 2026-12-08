use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

use pumpkin_data::dye_color::DyeColor;
use pumpkin_data::item::Item;
use pumpkin_data::item_stack::ItemStack;
use pumpkin_data::particle::Particle;
use pumpkin_data::tag;
use pumpkin_inventory::Inventory;
use pumpkin_inventory::crafting::crafting_inventory::CraftingInventory;
use pumpkin_inventory::crafting::crafting_screen_handler::match_crafting_recipe;
use pumpkin_inventory::crafting::recipe_provider::RecipeProvider;

use crate::entity::mob::spawn::SpawnRuleLevel;
use crate::entity::{EntityBase, mob::Mob, player::Player, r#type::from_type};
use crate::world::World;
use pumpkin_protocol::bedrock::server::actor_event::ActorEventID;
use pumpkin_util::math::vector3::Vector3;
use rand::RngExt;

pub const DEFAULT_AMBIENT_SOUND_INTERVAL: i32 = 120;

pub trait Animal: Mob {
    fn is_food(&self, item_stack: &ItemStack) -> bool;

    /// Vanilla `Animal.playEatingSound`, silent unless the animal overrides it.
    fn play_eating_sound(&self) {}

    /// `false` for animals whose breeding spawns no baby right away, like frogs laying spawn.
    fn spawns_offspring(&self) -> bool {
        true
    }

    /// Whether [`Self::on_bred_without_offspring`] mutates `BrainState` and must run inside the Brain
    /// lock rather than in the deferred effect phase.
    fn bred_without_offspring_updates_brain(&self) -> bool {
        false
    }

    /// Runs instead of spawning a baby when [`Self::spawns_offspring`] is `false`.
    /// When called as a guarded Brain update, `brain` is the initiating animal's state.
    fn on_bred_without_offspring(&self, _brain: Option<&mut crate::entity::ai::brain::BrainState>) {
    }

    fn can_fall_in_love(&self) -> bool {
        !self.get_mob_entity().is_in_love()
    }

    /// Whether breeding broadcasts the love hearts entity event.
    fn shows_breeding_hearts(&self) -> bool {
        true
    }

    /// Extra partner checks on top of the type and love checks in `BreedGoal`.
    fn can_mate(&self, _partner: &dyn EntityBase) -> bool {
        true
    }

    /// Returns `false` when a plugin cancels.
    fn set_in_love(&self, player: &Arc<Player>) -> bool {
        let Some(ticks) = self.approve_love(Some(player.entity_id()), 600) else {
            return false;
        };
        let mob_entity = self.get_mob_entity();
        mob_entity.set_love_ticks(ticks, Some(player.gameprofile.id));
        let entity = &mob_entity.living_entity.entity;
        entity.world.load().send_entity_status(
            entity,
            pumpkin_data::entity::EntityStatus::InLoveHearts,
            ActorEventID::InLoveHearts,
        );
        true
    }

    /// Animals prefer grass, then bright spots.
    fn animal_walk_target_value(
        &self,
        pos: &pumpkin_util::math::position::BlockPos,
        level: &dyn SpawnRuleLevel,
    ) -> f32 {
        if level.get_block(&pos.down()).id == pumpkin_data::Block::GRASS_BLOCK.id {
            return 10.0;
        }
        level.get_pathfinding_cost_from_light_levels(pos)
    }

    fn play_eating_sound(&self) {}

    fn use_player_item(&self, player: &Arc<Player>, item_stack: &mut ItemStack) {
        item_stack.decrement_unless_creative(player.gamemode.load(), 1);
    }

    fn write_animal_nbt(&self, nbt: &mut pumpkin_nbt::compound::NbtCompound) {
        let mob_entity = self.get_mob_entity();
        nbt.put_int("InLove", mob_entity.love_ticks.load(Relaxed));
        if let Some(uuid) = mob_entity.breeder.load() {
            nbt.put_uuid("LoveCause", uuid);
        }
    }

    fn read_animal_nbt(&self, nbt: &pumpkin_nbt::compound::NbtCompound) {
        let mob_entity = self.get_mob_entity();
        mob_entity
            .love_ticks
            .store(nbt.get_int("InLove").unwrap_or(0), Relaxed);
        mob_entity.breeder.store(nbt.get_uuid("LoveCause"));
    }

    fn animal_interact(&self, player: &Arc<Player>, item_stack: &mut ItemStack) -> bool {
        let mob_entity = self.get_mob_entity();
        if self.is_food(item_stack) {
            let age = mob_entity
                .living_entity
                .entity
                .age
                .load(std::sync::atomic::Ordering::Relaxed);

            if age == 0 && mob_entity.is_breeding_ready() && self.can_fall_in_love() {
                self.use_player_item(player, item_stack);
                if self.set_in_love(player) {
                    self.play_eating_sound();
                }
                return true;
            }

            if let Some(ageable) = self.as_ageable()
                && ageable.can_age_up()
            {
                self.use_player_item(player, item_stack);
                ageable.age_up(
                    crate::entity::ageable::get_speed_up_seconds_when_feeding(-age),
                    true,
                );

                let entity = &mob_entity.living_entity.entity;
                entity.world.load().spawn_particle(
                    entity.pos.load() + Vector3::new(0.0, f64::from(entity.height()), 0.0),
                    Vector3::new(0.5, 0.5, 0.5),
                    1.0,
                    7,
                    Particle::HappyVillager,
                );
                self.play_eating_sound();
                return true;
            }
        }

        false
    }
}

/// An animal's eating sound at full volume, skipped while it is silent.
pub fn play_eating_sound(mob: &dyn Mob, sound: pumpkin_data::sound::Sound, pitch: f32) {
    let living = &mob.get_mob_entity().living_entity;
    if living.entity.is_silent() {
        return;
    }
    living.entity.world.load().play_sound_fine(
        sound,
        living.sound_category(false),
        &living.entity.pos.load(),
        1.0,
        pitch,
    );
}

/// The base vanilla `Animal.canMate`: another mob of the same type, both in love.
#[must_use]
pub fn animal_can_mate(animal: &MobEntity, partner: &dyn Mob) -> bool {
    let entity = &animal.living_entity.entity;
    let partner_entity = partner.get_entity();
    partner_entity.entity_id != entity.entity_id
        && partner_entity.entity_type == entity.entity_type
        && animal.is_in_love()
        && partner.get_mob_entity().is_in_love()
}

/// Vanilla `EntityType.create(level, EntitySpawnReason.BREEDING)` at the parent's position.
#[must_use]
pub fn create_offspring(
    parent: &MobEntity,
    entity_type: &'static EntityType,
    world: &Arc<World>,
) -> Arc<dyn EntityBase> {
    from_type(
        entity_type,
        parent.living_entity.entity.pos.load(),
        world,
        Uuid::new_v4(),
    )
}

/// Vanilla `DyeColor.getMixedColor`: the dye the two dyes craft into, else either of them.
#[must_use]
pub fn get_mixed_color(color1: u8, color2: u8) -> u8 {
    find_color_mix_in_recipes(color1, color2).unwrap_or_else(|| {
        if rand::random::<bool>() {
            color1
        } else {
            color2
        }
    })
}

fn find_color_mix_in_recipes(color1: u8, color2: u8) -> Option<u8> {
    let dye_item = |color: u8| {
        let name = DyeColor::by_id(color)?.name();
        Item::from_registry_key(&format!("{name}_dye"))
    };
    let input = CraftingInventory::new(2, 1);
    input.set_stack(0, ItemStack::new(1, dye_item(color1)?));
    input.set_stack(1, ItemStack::new(1, dye_item(color2)?));
    let result = match_crafting_recipe(&input, None)?;
    let item = Item::from_registry_key(
        result
            .item_id
            .strip_prefix("minecraft:")
            .unwrap_or(&result.item_id),
    )?;
    get_dye_color_from_item(item)
}

#[must_use]
pub fn get_dye_color_from_item(item: &pumpkin_data::item::Item) -> Option<u8> {
    use pumpkin_data::data_component::DataComponent;
    use pumpkin_data::data_component_impl::{DyeImpl, get};

    for (id, component) in item.components {
        if *id == DataComponent::Dye {
            return Some(get::<DyeImpl>(*component).color.id());
        }
    }
    None
}

fn find_color_mix_in_recipes(
    world: &World,
    color1: DyeColor,
    color2: DyeColor,
) -> Option<DyeColor> {
    let dye_items = |color: DyeColor| {
        tag::Item::C_DYES
            .1
            .iter()
            .filter_map(|id| Item::from_id(*id))
            .filter(move |item| get_dye_color_from_item(item) == Some(color.id()))
    };
    let server = world.server.upgrade();
    let provider = server
        .as_ref()
        .map(|server| server.recipe_manager.as_ref() as &dyn RecipeProvider);
    for dye1 in dye_items(color1) {
        for dye2 in dye_items(color2) {
            let input = CraftingInventory::new(2, 1);
            input.set_stack(0, ItemStack::new(1, dye1));
            input.set_stack(1, ItemStack::new(1, dye2));
            if let Some(result) = match_crafting_recipe(&input, provider)
                && let Some(item) = Item::from_registry_key(&result.item_id)
                && let Some(color) = get_dye_color_from_item(item)
            {
                return Some(DyeColor::from(color));
            }
        }
    }
    None
}

#[must_use]
pub fn get_mixed_color(world: &World, color1: DyeColor, color2: DyeColor) -> DyeColor {
    find_color_mix_in_recipes(world, color1, color2).unwrap_or_else(|| {
        if rand::rng().random::<bool>() {
            color1
        } else {
            color2
        }
    })
}

/// Base experience of animals and water creatures, rolled on every death.
pub fn experience_reward<M: Mob + ?Sized>(mob: &M) -> u32 {
    1 + mob.get_random().random_range(0..3)
}

#[cfg(test)]
mod tests {
    use super::get_mixed_color;
    use pumpkin_data::dye_color::DyeColor;

    #[test]
    fn mixed_color_uses_the_two_dye_recipes() {
        let mix = |a: DyeColor, b: DyeColor| get_mixed_color(a.id(), b.id());
        assert_eq!(mix(DyeColor::Red, DyeColor::Yellow), DyeColor::Orange.id());
        assert_eq!(mix(DyeColor::Yellow, DyeColor::Red), DyeColor::Orange.id());
        assert_eq!(mix(DyeColor::White, DyeColor::Black), DyeColor::Gray.id());
        assert_eq!(mix(DyeColor::Blue, DyeColor::Red), DyeColor::Purple.id());
        assert_eq!(mix(DyeColor::Green, DyeColor::Blue), DyeColor::Cyan.id());
        assert_eq!(mix(DyeColor::Red, DyeColor::White), DyeColor::Pink.id());
    }
}
