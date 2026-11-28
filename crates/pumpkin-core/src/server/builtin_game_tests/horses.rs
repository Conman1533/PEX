use std::sync::{Arc, Mutex, PoisonError};

use pumpkin_data::Block;
use pumpkin_gametest::{GameTestHelper, GameTestResult};
use pumpkin_nbt::tag::NbtTag;
use pumpkin_util::math::{position::BlockPos, vector3::Vector3};

use super::build_stone_floor;

/// Stone walls `height` blocks high around the edge of a `width` by `depth` floor.
async fn build_pen(
    helper: &GameTestHelper,
    width: i32,
    depth: i32,
    height: i32,
) -> GameTestResult<()> {
    for x in 0..width {
        for z in 0..depth {
            if x == 0 || x == width - 1 || z == 0 || z == depth - 1 {
                for y in 1..=height {
                    helper
                        .set_block_default(&BlockPos::new(x, y, z), &Block::STONE)
                        .await?;
                }
            }
        }
    }
    Ok(())
}

/// How many forks of an `execute ... if entity` command passed, 0 when none did.
async fn passing_count(helper: &GameTestHelper, origin: BlockPos, command: &str) -> u32 {
    helper.execute_command(&origin, command).await.unwrap_or(0)
}

/// Vanilla `RunAroundLikeCrazyGoal`: an untamed horse with a rider runs about and, when the rider
/// is not a player, always bucks it off. A slime is a `#non_controlling_rider`, so it does not
/// steer the horse and the horse's own goals keep running.
pub(super) async fn test_horse_throws_untamed_rider(helper: GameTestHelper) -> GameTestResult<()> {
    build_stone_floor(&helper, 9, 9).await?;
    build_pen(&helper, 9, 9, 2).await?;
    let centre = BlockPos::new(4, 1, 4);
    helper
        .execute_command(
            &centre,
            "summon minecraft:horse ~ ~ ~ {Tame:0b,Temper:0,Age:0,PersistenceRequired:1b}",
        )
        .await?;
    helper
        .execute_command(
            &centre,
            "summon minecraft:slime ~ ~ ~ {Size:0,NoAI:1b,PersistenceRequired:1b}",
        )
        .await?;
    let riding = "execute as @e[type=minecraft:slime,distance=..8] on vehicle \
                  if entity @s[type=minecraft:horse]";
    helper
        .start_sequence()
        .then_execute_after(2, move |helper| async move {
            helper
                .execute_command(
                    &centre,
                    "ride @e[type=minecraft:slime,limit=1,sort=nearest] mount \
                     @e[type=minecraft:horse,limit=1,sort=nearest]",
                )
                .await?;
            let count = passing_count(&helper, centre, riding).await;
            helper.assert_true(
                count == 1,
                format!("the slime is not riding the horse ({count})"),
            )
        })
        .then_wait_until(move |helper| async move {
            let count = passing_count(&helper, centre, riding).await;
            helper.assert_true(count == 0, "the untamed horse still carries the slime")
        })
        .then_succeed();
    Ok(())
}

/// Vanilla `Donkey.canMate` and `getBreedOffspring`: a tame donkey and a tame horse in love find
/// each other through `BreedGoal(AbstractHorse.class)` and have a mule.
pub(super) async fn test_donkey_and_horse_breed_a_mule(
    helper: GameTestHelper,
) -> GameTestResult<()> {
    build_stone_floor(&helper, 9, 5).await?;
    build_pen(&helper, 9, 5, 2).await?;
    for (x, mob) in [(2, "horse"), (6, "donkey")] {
        helper
            .execute_command(
                &BlockPos::new(x, 1, 2),
                &format!(
                    "summon minecraft:{mob} ~ ~ ~ {{Tame:1b,Age:0,InLove:600,PersistenceRequired:1b}}"
                ),
            )
            .await?;
    }
    helper
        .start_sequence()
        .then_wait_until(|helper| async move {
            helper
                .assert_entity_present_in_box(
                    "minecraft:mule",
                    BlockPos::new(0, 1, 0),
                    BlockPos::new(8, 4, 4),
                )
                .await
        })
        .then_succeed();
    Ok(())
}

/// A mule's fastest step in a tick, in blocks, that only a panic reaches: `MountPanicGoal` runs
/// at 1.2 times its 0.175 movement speed and a random stroll at 0.7. Measured on stone, a hit mule
/// peaks at 0.11 to 0.17 blocks a tick and one left alone at 0.03 or less.
const MULE_PANIC_STEP: f64 = 0.08;

/// Vanilla `AbstractHorse.MountPanicGoal`: a hurt mule with no mob steering it panics, running
/// faster than any stroll. The hit is waited out first so its knockback does not count.
pub(super) async fn test_mule_panics_when_hit(helper: GameTestHelper) -> GameTestResult<()> {
    build_stone_floor(&helper, 13, 13).await?;
    build_pen(&helper, 13, 13, 2).await?;
    let centre = BlockPos::new(6, 1, 6);
    helper
        .execute_command(
            &centre,
            "summon minecraft:mule ~ ~ ~ {Age:0,PersistenceRequired:1b}",
        )
        .await?;
    helper
        .execute_command(
            &BlockPos::new(1, 1, 1),
            "summon minecraft:zombie ~ ~ ~ {NoAI:1b,PersistenceRequired:1b}",
        )
        .await?;
    let area_min = BlockPos::new(0, 1, 0);
    let area_max = BlockPos::new(12, 4, 12);
    let last_pos: Arc<Mutex<Option<(f64, f64)>>> = Arc::new(Mutex::new(None));
    let max_step: Arc<Mutex<f64>> = Arc::new(Mutex::new(0.0));
    helper
        .start_sequence()
        .then_execute_after(5, move |helper| async move {
            helper
                .execute_command(
                    &centre,
                    "damage @e[type=minecraft:mule,limit=1,sort=nearest] 1 minecraft:mob_attack \
                     by @e[type=minecraft:zombie,limit=1,sort=nearest]",
                )
                .await
                .map(|_| ())
        })
        .then_idle(8)
        .then_wait_until(move |helper| {
            let last_pos = last_pos.clone();
            let max_step = max_step.clone();
            async move {
                let x = helper
                    .entity_nbt_values("minecraft:mule", area_min, area_max, "Pos[0]")
                    .await?;
                let z = helper
                    .entity_nbt_values("minecraft:mule", area_min, area_max, "Pos[2]")
                    .await?;
                let pos = match (x.first().map(Vec::as_slice), z.first().map(Vec::as_slice)) {
                    (Some([NbtTag::Double(x)]), Some([NbtTag::Double(z)])) => (*x, *z),
                    other => return helper.assert_true(false, format!("no mule Pos: {other:?}")),
                };
                let previous = last_pos
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .replace(pos);
                let step = previous.map_or(0.0, |(x, z)| (pos.0 - x).hypot(pos.1 - z));
                let mut max = max_step.lock().unwrap_or_else(PoisonError::into_inner);
                *max = max.max(step);
                helper.assert_true(
                    step > MULE_PANIC_STEP,
                    format!("the mule has not run, fastest step {:.3} blocks", *max),
                )
            }
        })
        .then_succeed();
    Ok(())
}

/// Vanilla `SkeletonTrapGoal`: a trap skeleton horse with a living player within 10 blocks is
/// struck by a visual bolt, becomes a tame adult with a skeleton rider, and three more skeleton
/// horsemen spawn with it.
pub(super) async fn test_skeleton_trap_horse_spawns_riders(
    helper: GameTestHelper,
) -> GameTestResult<()> {
    build_stone_floor(&helper, 11, 11).await?;
    build_pen(&helper, 11, 11, 3).await?;
    let centre = BlockPos::new(5, 1, 5);
    helper
        .spawn_mock_player_at("minecraft:stick", Vector3::new(2.5, 1.0, 2.5))
        .await?;
    helper
        .execute_command(
            &centre,
            "summon minecraft:skeleton_horse ~ ~ ~ {SkeletonTrap:1b}",
        )
        .await?;
    let area_min = BlockPos::new(0, 1, 0);
    let area_max = BlockPos::new(10, 5, 10);
    helper
        .start_sequence()
        .then_wait_until(move |helper| async move {
            let horses = passing_count(
                &helper,
                centre,
                "execute if entity @e[type=minecraft:skeleton_horse,distance=..12]",
            )
            .await;
            let ridden = passing_count(
                &helper,
                centre,
                "execute as @e[type=minecraft:skeleton_horse,distance=..12] on passengers \
                 if entity @s[type=minecraft:skeleton]",
            )
            .await;
            helper.assert_true(
                horses == 4 && ridden == 4,
                format!("{horses} skeleton horses, {ridden} ridden by skeletons"),
            )?;
            let traps = helper
                .entity_nbt_values(
                    "minecraft:skeleton_horse",
                    area_min,
                    area_max,
                    "SkeletonTrap",
                )
                .await?;
            helper.assert_true(
                traps.iter().flatten().all(|tag| *tag == NbtTag::Byte(0)),
                format!("a horse is still a trap: {traps:?}"),
            )?;
            let tame = helper
                .entity_nbt_values("minecraft:skeleton_horse", area_min, area_max, "Tame")
                .await?;
            helper.assert_true(
                tame.iter().flatten().all(|tag| *tag == NbtTag::Byte(1)),
                format!("a skeleton horse is not tame: {tame:?}"),
            )
        })
        .then_succeed();
    Ok(())
}

/// Vanilla `ZombieHorse.addBehaviourGoals`: a `TemptGoal` (speed 1.25, `#zombie_horse_food`)
/// walks a zombie horse to a player holding a red mushroom.
pub(super) async fn test_zombie_horse_is_tempted_by_its_food(
    helper: GameTestHelper,
) -> GameTestResult<()> {
    build_stone_floor(&helper, 11, 5).await?;
    helper
        .spawn_mock_player_at("minecraft:red_mushroom", Vector3::new(9.5, 1.0, 2.5))
        .await?;
    helper
        .spawn_entity_at("minecraft:zombie_horse", Vector3::new(1.5, 1.0, 2.5))
        .await?;
    let near_player_min = BlockPos::new(6, 1, 1);
    let near_player_max = BlockPos::new(10, 3, 3);
    helper
        .start_sequence()
        .then_wait_until(move |helper| async move {
            helper
                .assert_entity_present_in_box(
                    "minecraft:zombie_horse",
                    near_player_min,
                    near_player_max,
                )
                .await
        })
        .then_succeed();
    Ok(())
}
