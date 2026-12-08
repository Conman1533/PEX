use crate::block::{
    BlockBehaviour, BlockIsReplacing, CanPlaceAtArgs, GetStateForNeighborUpdateArgs, OnPlaceArgs,
    PlacedArgs,
};
use crate::entity::EntityBase;
use pumpkin_data::block_properties::{Facing, WallTorchLikeProperties, WhiteBannerLikeProperties};
use pumpkin_data::{Block, BlockDirection, BlockStateId, FacingExt, HorizontalFacingExt};
use pumpkin_macros::pumpkin_block_from_tag;
use pumpkin_util::math::position::BlockPos;
use pumpkin_world::world::BlockAccessor;

use crate::block::entities::banner::BannerBlockEntity;
use std::sync::Arc;

#[pumpkin_block_from_tag("minecraft:banners")]
pub struct BannerBlock;

fn is_wall_banner(block: &Block) -> bool {
    block.name.ends_with("_wall_banner")
}

fn get_wall_banner_block(standing_block: &Block) -> Option<&Block> {
    if is_wall_banner(standing_block) {
        return Some(standing_block);
    }
    let color = standing_block.name.strip_suffix("_banner")?;
    Block::from_name(&format!("{color}_wall_banner"))
}

impl BlockBehaviour for BannerBlock {
    fn placed(&self, args: PlacedArgs<'_>) {
        let entity = BannerBlockEntity::new(*args.position);
        args.world.add_block_entity(Arc::new(entity));
    }

    fn on_place(&self, args: OnPlaceArgs<'_>) -> BlockStateId {
        if args.direction == BlockDirection::Down && can_place_standing(args.world, args.position) {
            let mut props = WhiteBannerLikeProperties::default(args.block);
            props.rotation = args.player.get_entity().get_flipped_rotation_16();
            return props.to_state_id(args.block);
        }

        let mut directions = args.player.get_entity().get_entity_facing_order();
        if args.replacing == BlockIsReplacing::None {
            let face = args.direction.to_facing();
            let mut i = 0;
            while i < directions.len() && directions[i] != face {
                i += 1;
            }
            if i > 0 {
                directions.copy_within(0..i, 1);
                directions[0] = face;
            }
        }

        for dir in directions {
            if dir == Facing::Down {
                if can_place_standing(args.world, args.position) {
                    let mut props = WhiteBannerLikeProperties::default(args.block);
                    props.rotation = args.player.get_entity().get_flipped_rotation_16();
                    return props.to_state_id(args.block);
                }
            } else if dir != Facing::Up
                && can_place_wall(args.world, args.position, dir.to_block_direction())
                && let Some(wall_block) = get_wall_banner_block(args.block)
                && let Some(facing) = dir.opposite().to_horizontal_facing()
            {
                let mut props = WallTorchLikeProperties::default(wall_block);
                props.facing = facing;
                return props.to_state_id(wall_block);
            }
        }

        Block::AIR.default_state.id
    }

    fn can_place_at(&self, args: CanPlaceAtArgs<'_>) -> bool {
        if args.player.is_none() {
            if is_wall_banner(args.block) {
                let props = WallTorchLikeProperties::from_state_id(args.state.id);
                return can_place_wall(
                    args.block_accessor,
                    args.position,
                    props.facing.to_block_direction().opposite(),
                );
            }
            return can_place_standing(args.block_accessor, args.position);
        }

        if can_place_standing(args.block_accessor, args.position) {
            return true;
        }
        for dir in BlockDirection::horizontal() {
            if can_place_wall(args.block_accessor, args.position, dir.to_block_direction()) {
                return true;
            }
        }
        false
    }

    fn get_state_for_neighbor_update(
        &self,
        args: GetStateForNeighborUpdateArgs<'_>,
    ) -> BlockStateId {
        if is_wall_banner(args.block) {
            let props = WallTorchLikeProperties::from_state_id(args.state_id);
            let support_dir = props.facing.to_block_direction().opposite();
            if args.direction == support_dir
                && !can_place_wall(args.world, args.position, support_dir)
            {
                return Block::AIR.default_state.id;
            }
        } else if args.direction == BlockDirection::Down
            && !can_place_standing(args.world, args.position)
        {
            return Block::AIR.default_state.id;
        }
        args.state_id
    }
}

fn can_place_standing(world: &dyn BlockAccessor, position: &BlockPos) -> bool {
    world.get_block_state(&position.down()).is_solid()
}

fn can_place_wall(
    world: &dyn BlockAccessor,
    position: &BlockPos,
    support_dir: BlockDirection,
) -> bool {
    world
        .get_block_state(&position.offset(support_dir.to_offset()))
        .is_solid()
}

#[cfg(test)]
mod tests {
    use super::*;
    use BlockDirection::{Down, East, North, South, Up, West};

    #[test]
    fn wall_banners_use_their_matching_standing_banner_loot_table() {
        for color in [
            "white",
            "orange",
            "magenta",
            "light_blue",
            "yellow",
            "lime",
            "pink",
            "gray",
            "light_gray",
            "cyan",
            "purple",
            "blue",
            "brown",
            "green",
            "red",
            "black",
        ] {
            let wall = Block::from_name(&format!("{color}_wall_banner")).unwrap();
            let standing = Block::from_name(&format!("{color}_banner")).unwrap();
            assert_eq!(crate::block::standing_variant(wall), Some(standing));
            assert_eq!(crate::block::standing_variant(standing), None);
            assert!(
                pumpkin_data::loot_table::get_loot_table(&format!(
                    "minecraft:blocks/{}",
                    standing.name
                ))
                .is_some()
            );
        }
        assert_eq!(crate::block::standing_variant(&Block::STONE), None);
        assert_eq!(
            crate::block::standing_variant(&Block::WALL_TORCH),
            Some(&Block::TORCH)
        );
        assert_eq!(
            crate::block::standing_variant(&Block::OAK_WALL_SIGN),
            Some(&Block::OAK_SIGN)
        );
    }

    #[test]
    fn floor_or_wall_follows_placement_order() {
        let supports = |d| matches!(d, Down | North);
        assert_eq!(
            select_support([Down, North, South, East, West, Up], supports),
            Some(Down)
        );
        assert_eq!(
            select_support([North, Down, South, East, West, Up], supports),
            Some(North)
        );
    }

    #[test]
    fn wall_candidate_is_computed_before_item_selects_variant() {
        // The first horizontal direction has no support, but Vanilla still uses
        // the wall state found later rather than the intervening floor candidate.
        assert_eq!(
            select_support([North, Down, South, East, West, Up], |d| matches!(
                d,
                Down | South
            )),
            Some(South)
        );
    }

    #[test]
    fn ceiling_is_ignored_and_missing_support_rejects_placement() {
        let directions = [Up, North, Down, South, East, West];
        assert_eq!(select_support(directions, |d| d == Up), None);
        assert_eq!(select_support(directions, |_| false), None);
        assert_eq!(select_support(directions, |d| d == Down), Some(Down));
    }

    #[test]
    fn losing_support_removes_banner_immediately_but_other_updates_do_not() {
        let standing = &Block::WHITE_BANNER;
        let state_id = standing.default_state.id;
        assert_eq!(
            state_after_neighbor_update(standing, state_id, Down, BlockStateId::AIR),
            BlockStateId::AIR
        );
        assert_eq!(
            state_after_neighbor_update(standing, state_id, North, BlockStateId::AIR),
            state_id
        );
        assert_eq!(
            state_after_neighbor_update(standing, state_id, Down, Block::STONE.default_state.id),
            state_id
        );
        let wall = &Block::WHITE_WALL_BANNER;
        for support in [North, South, East, West] {
            let mut props = WhiteWallBannerProperties::default(wall);
            props.facing = support.opposite().to_cardinal_direction();
            let state_id = props.to_state_id(wall);
            assert_eq!(
                state_after_neighbor_update(wall, state_id, support, BlockStateId::AIR),
                BlockStateId::AIR
            );
            assert_eq!(
                state_after_neighbor_update(wall, state_id, Down, BlockStateId::AIR),
                state_id
            );
            assert_eq!(
                state_after_neighbor_update(wall, state_id, support, Block::STONE.default_state.id),
                state_id
            );
        }
    }

    #[test]
    fn every_banner_color_faces_away_from_its_wall_support() {
        for color in [
            "white",
            "orange",
            "magenta",
            "light_blue",
            "yellow",
            "lime",
            "pink",
            "gray",
            "light_gray",
            "cyan",
            "purple",
            "blue",
            "brown",
            "green",
            "red",
            "black",
        ] {
            let standing = Block::from_name(&format!("{color}_banner")).unwrap();
            assert_eq!(support_direction(standing, standing.default_state.id), Down);
            let wall = Block::from_name(&format!("{color}_wall_banner")).unwrap();
            for direction in [North, South, East, West] {
                let mut props = WhiteWallBannerProperties::default(wall);
                props.facing = direction.opposite().to_cardinal_direction();
                assert_eq!(support_direction(wall, props.to_state_id(wall)), direction);
            }
        }
    }
}
