#[allow(clippy::wildcard_imports)]
use super::*;
use crate::item::registry::should_try_block_placement;
use pumpkin_protocol::bedrock::server::inventory_transaction::{HandSlot, UseItemTransactionData};

/// `ReleaseItem` action for the end of eating or drinking (0 is letting go of a bow).
const RELEASE_ITEM_CONSUME: i32 = 1;

impl BedrockClient {
    fn correct_rejected_food_use(&self, player: &Player) {
        // Holding use can repeat rejected transactions. Limit prediction corrections
        // to every 20 ticks, without indefinitely trusting a previously sent snapshot.
        const CORRECTION_INTERVAL_TICKS: i32 = 20;
        let tick = player.tick_counter.load(Ordering::Relaxed);
        let recently_corrected = self.last_food_rejection_tick.load().is_some_and(|last| {
            tick >= last && tick.saturating_sub(last) < CORRECTION_INTERVAL_TICKS
        });
        let has_active_use = player
            .living_entity
            .item_in_use
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some();
        if recently_corrected && !has_active_use {
            return;
        }
        if player.has_client_loaded() {
            self.last_food_rejection_tick.store(Some(tick));
        }
        player.living_entity.clear_active_hand();
        player.send_health();
    }

    #[allow(clippy::too_many_lines, clippy::collapsible_if, clippy::unreachable)]
    pub fn handle_inventory_action(&self, player: &Arc<Player>, packet: SInventoryTransaction) {
        tracing::debug!("handle_inventory_action: packet={:?}", packet);
        let mut inventory_updated = false;
        let mut updates = Vec::new();
        let result = 0u8;

        if packet.actions.is_empty() && packet.legacy_request_id.0 != 0 {
            let mut player_screen_handler = player
                .player_screen_handler
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for legacy_slot in &packet.legacy_set_item_slots {
                // Legacy slots may name the container instead of its id
                let mapped_window_id = match i32::from(legacy_slot.container_id) {
                    28 | 29 => WINDOW_ID_INVENTORY, // HotBar or Inventory
                    6 | WINDOW_ID_ARMOUR => WINDOW_ID_ARMOUR,
                    34 | WINDOW_ID_OFF_HAND => WINDOW_ID_OFF_HAND,
                    other => other,
                };
                for &slot_id in &legacy_slot.slots {
                    if let Some(screen_slot) =
                        map_bedrock_slot_to_screen_handler(mapped_window_id, slot_id as u32)
                    {
                        let current_stack = player_screen_handler
                            .get_slot(screen_slot)
                            .get_cloned_stack();
                        if !current_stack.is_empty() {
                            player.drop_item(current_stack);

                            player_screen_handler
                                .get_slot(screen_slot)
                                .set_stack(ItemStack::EMPTY.clone());
                            player_screen_handler
                                .set_received_stack(screen_slot, ItemStack::EMPTY.clone());

                            record_update(
                                &mut updates,
                                FullContainerName {
                                    container_name: match legacy_slot.container_id {
                                        28 => ContainerName::HotBar,
                                        _ => ContainerName::Inventory,
                                    },
                                    dynamic_id: None,
                                },
                                slot_id,
                                ItemStack::EMPTY,
                            );
                            inventory_updated = true;
                        }
                    }
                }
            }
            player_screen_handler.send_content_updates();
            drop(player_screen_handler);
        }

        // In an item use the actions are the client's prediction of what the use does to its
        // inventory. The server works the result out itself, as for Java, and sends it back.
        let predicted = matches!(
            packet.transaction_data,
            TransactionData::UseItem(_)
                | TransactionData::UseItemOnEntity(_)
                | TransactionData::ReleaseItem(_)
        );
        for action in packet.actions.iter().filter(|_| !predicted) {
            use pumpkin_protocol::bedrock::server::inventory_transaction::InventoryActionSource;
            let source_type = InventoryActionSource::from(action.source_type);
            if source_type == InventoryActionSource::World {
                let old_stack = descriptor_to_stack(&action.old_item);
                let new_stack = descriptor_to_stack(&action.new_item);
                if old_stack.is_empty() && !new_stack.is_empty() {
                    player.drop_item(new_stack);
                }
            } else if let Some(window_id) = action.window_id {
                if let Some(screen_slot) =
                    map_bedrock_slot_to_screen_handler(window_id, action.inventory_slot)
                {
                    let item_stack = descriptor_to_stack(&action.new_item);

                    let mut player_screen_handler = player
                        .player_screen_handler
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);

                    let is_armor_equipped = player_screen_handler
                        .get_slot(screen_slot)
                        .get_stack()
                        .are_equal(&item_stack);

                    if !is_armor_equipped {
                        player.sync_screen_slot_equipment(screen_slot, &item_stack);
                    }

                    player_screen_handler
                        .get_slot(screen_slot)
                        .set_stack(item_stack.clone());
                    player_screen_handler.set_received_stack(screen_slot, item_stack);
                    player_screen_handler.send_content_updates();
                    drop(player_screen_handler);

                    inventory_updated = true;
                }
            }
        }

        if inventory_updated {
            let slots = player
                .inventory()
                .main_inventory
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .map(NetworkItemStackDescriptor::from)
                .collect();
            self.try_enqueue_client_packet(&CInventoryContent {
                container_id: VarUInt(0),
                slots,
                full_container_name: FullContainerName {
                    container_name: ContainerName::Inventory,
                    dynamic_id: None,
                },
                storage_item: NetworkItemStackDescriptor::default(),
            });
        }

        match packet.transaction_data {
            TransactionData::Normal(_data) => {
                // Actions are already applied to the inventory screen handler above.
            }
            TransactionData::Mismatch(_data) => {
                // Actions are already applied to the inventory screen handler above.
            }
            TransactionData::UseItem(data) => {
                let face = match data.block_face {
                    0 => BlockDirection::Down,
                    2 => BlockDirection::North,
                    3 => BlockDirection::South,
                    4 => BlockDirection::West,
                    5 => BlockDirection::East,
                    _ => BlockDirection::Up,
                };
                let world = player.world();
                let Some(server) = world.server.upgrade() else {
                    return;
                };

                if player.gamemode.load() == GameMode::Spectator && data.action_type.0 != 0 {
                    return;
                }

                if data.action_type.0 == 0 {
                    // Click block
                    let client_stack = descriptor_to_stack(&data.item_in_hand);

                    let mut held_item = player.inventory().held_item();
                    if !client_stack.is_empty()
                        && (held_item.is_empty() || held_item.item.id != client_stack.item.id)
                    {
                        held_item = client_stack;
                    }

                    let before_use = held_item.clone();
                    let result = server.block_registry.use_with_item(
                        block,
                        player,
                        &data.block_position,
                        &BlockHitResult {
                            face: &face,
                            cursor_pos: &data.click_position,
                        },
                        &mut held_item,
                        &EquipmentSlot::MAIN_HAND,
                        &server,
                        &world,
                    );

                    if result.consumes_action() {
                        if !held_item.are_equal(&before_use) {
                            if before_use.is_damageable() && held_item.is_empty() {
                                player.increment_stat(
                                    pumpkin_data::statistic::StatisticCategory::Broken,
                                    i32::from(before_use.item.id),
                                    1,
                                );
                                player.world().send_entity_status(
                                    player.get_entity(),
                                    crate::entity::equipment_break_status(
                                        &EquipmentSlot::MAIN_HAND,
                                    ),
                                    ActorEventID::None,
                                );
                            }
                            let selected = player.inventory().get_selected_slot() as usize;
                            player.inventory().set_held_item(held_item.clone());
                            player.sync_hand_slot(selected, held_item);
                        }
                        return;
                    }

                    if matches!(result, BlockActionResult::PassToDefaultBlockAction) {
                        let result = server.block_registry.on_use(
                            block,
                            player,
                            &data.block_position,
                            &BlockHitResult {
                                face: &face,
                                cursor_pos: &data.click_position,
                            },
                            &server,
                            &world,
                        );

                        if result.consumes_action() {
                            return;
                        }
                    }

                    let mut stack = held_item;
                    if !stack.is_empty() {
                        let item_id = stack.item.id;
                        let before = stack.clone();
                        player.increment_stat(
                            pumpkin_data::statistic::StatisticCategory::Used,
                            item_id as i32,
                            1,
                        );
                        let item_result = server.item_registry.use_on_block(
                            &mut stack,
                            player,
                            data.block_position,
                            face,
                            data.click_position,
                            block,
                            &server,
                        );

                        if should_try_block_placement(&item_result) {
                            let item_id = stack.item.id;
                            if let Some(placed_block) = pumpkin_data::Block::from_item_id(item_id) {
                                let dummy_use_item_on =
                                    pumpkin_protocol::java::server::play::SUseItemOn {
                                        hand: VarInt(0),
                                        position: data.block_position,
                                        face: VarInt(i32::from(data.block_face)),
                                        cursor_pos: data.click_position,
                                        inside_block: false,
                                        is_against_world_border: false,
                                        sequence: VarInt(0),
                                    };

                                if let Ok(Some(_)) = server.block_registry.place_block(
                                    player,
                                    placed_block,
                                    &server,
                                    &dummy_use_item_on,
                                    data.block_position,
                                    face,
                                ) && player.gamemode.load() != GameMode::Creative
                                {
                                    stack.decrement(1);
                                }
                            }
                        }
                        if before.is_damageable() && stack.is_empty() {
                            player.increment_stat(
                                pumpkin_data::statistic::StatisticCategory::Broken,
                                item_id as i32,
                                1,
                            );
                            player.world().send_entity_status(
                                player.get_entity(),
                                crate::entity::equipment_break_status(&EquipmentSlot::MAIN_HAND),
                                ActorEventID::None,
                            );
                        }
                        player.inventory().set_held_item(stack);
                    }
                } else if data.action_type.0 == 1 {
                    let hand = match data.hand {
                        HandSlot::Mainhand => Hand::Right,
                        HandSlot::Offhand => Hand::Left,
                    };
                    // A click on a block already ran the item's own use when the block passed;
                    // a click-air right behind it for the same press must not run it again.
                    let tick = player.tick_counter.load(Ordering::Relaxed);
                    let just_used = self
                        .last_block_use_fallthrough_tick
                        .load()
                        .is_some_and(|last| tick >= last && tick - last <= 1);
                    if !just_used {
                        self.use_item_in_air(player, &server, hand);
                    }
                    if !held.is_empty() {
                        player.increment_stat(
                            pumpkin_data::statistic::StatisticCategory::Used,
                            held.item.id as i32,
                            1,
                        );
                    }

                    let event = PlayerInteractEvent::new(
                        player,
                        InteractAction::RightClickAir,
                        &pumpkin_data::Block::AIR,
                        None,
                    );

                    let stack_for_use = held.clone();

                    {
                        let mut cooldown_active = false;
                        if let Some(cooldown) = held.get_use_cooldown() {
                            let group = cooldown
                                .cooldown_group
                                .clone()
                                .unwrap_or_else(|| held.item.registry_key.to_string());
                            if player.is_on_cooldown(&group) {
                                cooldown_active = true;
                            }
                        }

                        if !cooldown_active {
                            // Bedrock can repeat click-air while using an item. Do not
                            // restart its server-side use timer on these timed inputs.
                            let already_using =
                                player.living_entity.item_use_time.load(Ordering::Relaxed) > 0
                                    && player
                                        .living_entity
                                        .item_in_use
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                                        .as_ref()
                                        .is_some_and(|item| {
                                            item.are_items_and_components_equal(&held)
                                        });
                            if !already_using
                                && held.get_data_component::<ConsumableImpl>().is_some()
                            {
                                if held
                                    .get_data_component::<FoodImpl>()
                                    .is_none_or(|food| player.can_eat(food.can_always_eat))
                                {
                                    player.living_entity.set_active_hand(
                                        hand,
                                        held.clone(),
                                        held.get_max_use_time(),
                                    );
                                } else {
                                    // Correct predicted eating when the server's food
                                    // level is already full, even if it has not changed.
                                    self.correct_rejected_food_use(player);
                                }
                            }
                            if let Some(equippable) = held.get_data_component::<EquippableImpl>() {
                                let should_change = {
                                    let inventory = player.inventory();
                                    let equipment_guard = inventory
                                        .entity_equipment
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                                    let current_equipped = equipment_guard.get(equippable.slot);
                                    !current_equipped.are_items_and_components_equal(&held)
                                };
                                if should_change {
                                    player.enqueue_equipment_change(equippable.slot, &held);

                                    let inventory = player.inventory();
                                    let mut equipment_guard = inventory
                                        .entity_equipment
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                                    let equip_item = equipment_guard
                                        .equipment
                                        .entry(equippable.slot.clone())
                                        .or_insert_with(|| ItemStack::EMPTY.clone());
                                    if equip_item.is_empty() {
                                        *equip_item = held.clone();
                                        held.decrement_unless_creative(player.gamemode.load(), 1);
                                    } else {
                                        let old_held = held.clone();
                                        held = equip_item.clone();
                                        *equip_item = old_held;
                                    }
                                    drop(equipment_guard);
                                    player.inventory().set_stack_in_hand(hand, held.clone());
                                }
                            }
                        }
                    }

                    send_cancellable_blocking! {{
                        &server;
                        event;
                        'after: {
                            server.item_registry.on_use(&stack_for_use, player, hand);
                        }
                    }}
                }
            }
            TransactionData::UseItemOnEntity(data) => {
                let action = match data.action_type.0 {
                    // Bedrock does not distinguish an entity hit position here. ItemInteract is
                    // therefore exposed as the general Interact action rather than InteractAt.
                    0 | 2 => ActionType::Interact,
                    1 => ActionType::Attack,
                    action => {
                        tracing::warn!("invalid UseItemOnEntity action type {action}");
                        return;
                    }
                };
                let Ok(target_runtime_id) = i32::try_from(data.target_entity_runtime_id.0) else {
                    tracing::warn!(
                        "invalid UseItemOnEntity target runtime ID {}",
                        data.target_entity_runtime_id.0
                    );
                    return;
                };

                let world = player.world();
                let Some(target) = world.get_entity_by_id(target_runtime_id) else {
                    return;
                };
                if !player.can_interact_with_entity(target.as_ref(), 1.0) {
                    return;
                }
                let Some(server) = world.server.upgrade() else {
                    return;
                };

                let mut event = PlayerInteractEntityEvent::new(
                    player,
                    target.clone(),
                    action,
                    None,
                    player.get_entity().is_sneaking(),
                );
                event = server.plugin_manager.fire_blocking(&server, event);
                if event.cancelled {
                    return;
                }

                match event.action {
                    ActionType::Interact | ActionType::InteractAt => {
                        let mut stack = player.inventory().held_item();
                        let item_id = stack.item.id;
                        let before = stack.clone();
                        let native_interaction = event.target.interact_with_hand(
                            player,
                            &mut stack,
                            pumpkin_util::Hand::Right,
                        );
                        if !native_interaction
                            .unwrap_or_else(|| event.target.interact(player, &mut stack))
                        {
                            server
                                .item_registry
                                .use_on_entity(&mut stack, player, event.target);
                        }
                        if native_interaction.is_none() && !stack.are_equal(&before) {
                            player.increment_stat(
                                pumpkin_data::statistic::StatisticCategory::Used,
                                item_id as i32,
                                1,
                            );
                            if before.is_damageable() && stack.is_empty() {
                                player.increment_stat(
                                    pumpkin_data::statistic::StatisticCategory::Broken,
                                    item_id as i32,
                                    1,
                                );
                                player.world().send_entity_status(
                                    player.get_entity(),
                                    crate::entity::equipment_break_status(
                                        &EquipmentSlot::MAIN_HAND,
                                    ),
                                    ActorEventID::None,
                                );
                            }
                        }
                        player.inventory().set_held_item(stack);
                    }
                    ActionType::Attack => {
                        if !Self::attack_allowed(player, &server, &world, &event.target) {
                            return;
                        }
                        player.attack(&event.target);
                    }
                }
            }
            // The end of the client's own eating or drinking animation. The server finishes the
            // use on its own tick, as for a Java client, which sends nothing here; letting this
            // clear the hand would cancel a meal the server is a tick or two from finishing.
            TransactionData::ReleaseItem(data) if data.action_type.0 == RELEASE_ITEM_CONSUME => {}
            TransactionData::ReleaseItem(_data) => {
                let item_in_use = player
                    .living_entity
                    .item_in_use
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                if let Some(stack) = item_in_use {
                    let Some(server) = player.world().server.upgrade() else {
                        return;
                    };
                    server.item_registry.on_stopped_using(&stack, player);
                }
                player.living_entity.clear_active_hand();
            }
        }

        if packet.legacy_request_id.0 != 0 {
            use pumpkin_protocol::bedrock::client::item_stack_response::{
                CItemStackResponse, ItemStackResponseContainerInfo, ItemStackResponseInfo,
                ItemStackResponseSlotInfo,
            };

            let mut container_infos = Vec::new();
            if result == 0 {
                for update in updates {
                    let container_info = container_infos.iter_mut().find(
                        |info: &&mut ItemStackResponseContainerInfo| {
                            info.full_container_name == update.container_name
                        },
                    );

                    let slot_info = ItemStackResponseSlotInfo {
                        requested_slot: update.slot_id,
                        slot: update.slot_id,
                        amount: update.count,
                        item_stack_net_id: update.stack_id,
                        custom_name: String::new(),
                        filtered_custom_name: String::new(),
                        durability_correction: VarInt(0),
                    };

                    if let Some(info) = container_info {
                        info.slots.push(slot_info);
                    } else {
                        container_infos.push(ItemStackResponseContainerInfo {
                            full_container_name: update.container_name.clone(),
                            slots: vec![slot_info],
                        });
                    }
                }
            }

            self.try_enqueue_client_packet(&CItemStackResponse {
                responses: vec![ItemStackResponseInfo {
                    result,
                    client_request_id: packet.legacy_request_id,
                    containers: container_infos,
                }],
            });
        }
    }

    /// A Bedrock click on a block (`UseItem` action 0), with the steps of the Java
    /// `handle_use_item_on`. The client's item in hand and its predicted slot changes are not
    /// trusted: the server uses its own inventory. Afterwards the client gets the server's copy of
    /// the clicked block, the block beside it and the hand slot, so a refused use or placement
    /// leaves no ghost block and no wrong count.
    fn use_item_on_block(
        &self,
        player: &Arc<Player>,
        server: &Arc<Server>,
        world: &Arc<crate::world::World>,
        data: &UseItemTransactionData,
        face: BlockDirection,
    ) {
        let hand = match data.hand {
            HandSlot::Mainhand => Hand::Right,
            HandSlot::Offhand => Hand::Left,
        };
        if !Self::use_item_on_block_inner(player, server, world, data, face, hand) {
            // A Java client follows a click on a block that passes with a `UseItem`; a Bedrock
            // client sends one transaction, so the server takes that step itself.
            self.last_block_use_fallthrough_tick
                .store(Some(player.tick_counter.load(Ordering::Relaxed)));
            self.use_item_in_air(player, server, hand);
        }

        let position = data.block_position;
        self.resend_block(world, position);
        self.resend_block(world, position.offset(face.to_offset()));
        let slot = if hand == Hand::Right {
            player.inventory().get_selected_slot() as usize
        } else {
            PlayerInventory::OFF_HAND_SLOT
        };
        player.try_send_slot_set_packet(
            &pumpkin_protocol::java::client::play::CSetPlayerInventory::new(
                (slot as i32).into(),
                &pumpkin_protocol::codec::item_stack_seralizer::ItemStackSerializer::from(
                    player.inventory().get_stack_in_hand(hand),
                ),
            ),
        );
    }

    /// Returns whether the click was used up; when it wasn't, the item's own use comes next.
    fn use_item_on_block_inner(
        player: &Arc<Player>,
        server: &Arc<Server>,
        world: &Arc<crate::world::World>,
        data: &UseItemTransactionData,
        face: BlockDirection,
        hand: Hand,
    ) -> bool {
        let position = data.block_position;
        if !player.can_interact_with_block_at(&position, 1.0) {
            return true;
        }
        player.update_last_action_time();
        let inventory = player.inventory();
        let mut item = inventory.get_stack_in_hand(hand);
        player.increment_stat(
            pumpkin_data::statistic::StatisticCategory::Used,
            item.item.id as i32,
            1,
        );
        let block = world.get_block(&position);
        let mut event = PlayerInteractEvent::new(
            player,
            InteractAction::RightClickBlock,
            block,
            Some(position),
        );
        server.plugin_manager.fire_blocking(server, &mut event);
        if event.cancelled {
            return true;
        }
        if player.gamemode.load() == GameMode::Spectator {
            if let Some(factory) = server
                .block_registry
                .get_screen_handler_factory(block, player, &position, server, world)
            {
                player.open_handled_screen(factory.as_ref(), Some(position));
            }
            return true;
        }

        let hit = BlockHitResult {
            face: &face,
            cursor_pos: &data.click_position,
        };
        // Sneaking with something in either hand skips the block's own use, so a sneaking
        // player places against a chest instead of opening it.
        let hands_empty = inventory.held_item().is_empty() && inventory.off_hand_item().is_empty();
        if !player.get_entity().is_sneaking() || hands_empty {
            let result = server.block_registry.use_with_item(
                block,
                player,
                &position,
                &hit,
                &mut item,
                &EquipmentSlot::from_hand(hand),
                server,
                world,
            );
            if result.consumes_action() {
                return true;
            }
            if matches!(result, BlockActionResult::PassToDefaultBlockAction)
                && server
                    .block_registry
                    .on_use(block, player, &position, &hit, server, world)
                    .consumes_action()
            {
                return true;
            }
        }
        if item.is_empty() {
            return true;
        }

        let before = item.clone();
        let item_result = server.item_registry.use_on_block(
            &mut item,
            player,
            position,
            face,
            data.click_position,
            block,
            server,
        );
        let placed = should_try_block_placement(&item_result)
            && pumpkin_data::Block::from_item_id(item.item.id).is_some_and(|placed_block| {
                Self::place_block(player, server, world, placed_block, data, face, hand)
            });
        if placed {
            // SolidBucketItem.useOn swaps in the empty bucket after placing the block.
            if item.item.id == pumpkin_data::item::Item::POWDER_SNOW_BUCKET.id {
                item = crate::item::items::bucket::get_empty_success_item(item, player);
            } else if player.gamemode.load() != GameMode::Creative {
                item.decrement(1);
            }
        }

        Self::store_hand_item(player, world, hand, &before, item);
        placed || item_result.consumes_action()
    }

    /// Puts the used item back in the hand, with the break status and stat when it ran out.
    fn store_hand_item(
        player: &Arc<Player>,
        world: &Arc<crate::world::World>,
        hand: Hand,
        before: &ItemStack,
        item: ItemStack,
    ) {
        let inventory = player.inventory();
        if !before.is_empty() && item.is_empty() {
            if before.is_damageable() {
                player.increment_stat(
                    pumpkin_data::statistic::StatisticCategory::Broken,
                    before.item.id as i32,
                    1,
                );
            }
            world.send_entity_status(
                player.get_entity(),
                crate::entity::equipment_break_status(&EquipmentSlot::from_hand(hand)),
                ActorEventID::None,
            );
        }
        if !item.are_equal(before) {
            inventory.set_stack_in_hand(hand, item.clone());
            player
                .living_entity
                .send_equipment_changes(&[(EquipmentSlot::from_hand(hand), item)]);
        }
    }

    /// Places the held block item, as the Java `run_is_block_place`. Returns whether it placed.
    fn place_block(
        player: &Arc<Player>,
        server: &Arc<Server>,
        world: &Arc<crate::world::World>,
        block: &'static pumpkin_data::Block,
        data: &UseItemTransactionData,
        face: BlockDirection,
        hand: Hand,
    ) -> bool {
        let use_item_on = pumpkin_protocol::java::server::play::SUseItemOn {
            hand: VarInt(i32::from(hand == Hand::Left)),
            position: data.block_position,
            face: VarInt(face.to_index() as i32),
            cursor_pos: data.click_position,
            inside_block: false,
            is_against_world_border: false,
            sequence: VarInt(0),
        };
        let Ok(Some((placed_at, new_state))) = server.block_registry.place_block(
            player,
            block,
            server,
            &use_item_on,
            data.block_position,
            face,
        ) else {
            return false;
        };
        // BlockItem.place: sculk sensors and wardens hear it.
        world.game_event(
            pumpkin_data::game_event::GameEvent::BlockPlace,
            placed_at.to_centered_f64(),
            crate::world::vibration::GameEventContext::of(Some(player.clone()), Some(new_state)),
        );
        true
    }

    /// A use of the held item that isn't on a block (`UseItem` action 1), or a click on a block
    /// that the block and the item's block use passed on: eating, drinking, equipping, throwing,
    /// buckets. The Java `UseItem` path.
    fn use_item_in_air(&self, player: &Arc<Player>, server: &Arc<Server>, hand: Hand) {
        let mut held = player.inventory().get_stack_in_hand(hand);
        if !held.is_empty() {
            player.increment_stat(
                pumpkin_data::statistic::StatisticCategory::Used,
                held.item.id as i32,
                1,
            );
        }

        let event = PlayerInteractEvent::new(
            player,
            InteractAction::RightClickAir,
            &pumpkin_data::Block::AIR,
            None,
        );

        let stack_for_use = held.clone();

        {
            let mut cooldown_active = false;
            if let Some(cooldown) = held.get_use_cooldown() {
                let group = cooldown
                    .cooldown_group
                    .clone()
                    .unwrap_or_else(|| held.item.registry_key.to_string());
                if player.is_on_cooldown(&group) {
                    cooldown_active = true;
                }
            }

            if !cooldown_active {
                // Bedrock can repeat click-air while using an item. Do not
                // restart its server-side use timer on these timed inputs.
                let already_using = player.living_entity.item_use_time.load(Ordering::Relaxed) > 0
                    && player
                        .living_entity
                        .item_in_use
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .as_ref()
                        .is_some_and(|item| item.are_items_and_components_equal(&held));
                if !already_using && held.get_data_component::<ConsumableImpl>().is_some() {
                    if held
                        .get_data_component::<FoodImpl>()
                        .is_none_or(|food| player.can_eat(food.can_always_eat))
                    {
                        player.living_entity.set_active_hand(
                            hand,
                            held.clone(),
                            held.get_max_use_time(),
                        );
                    } else {
                        // Correct predicted eating when the server's food
                        // level is already full, even if it has not changed.
                        self.correct_rejected_food_use(player);
                    }
                }
                if let Some(equippable) = held.get_data_component::<EquippableImpl>() {
                    let should_change = {
                        let inventory = player.inventory();
                        let equipment_guard = inventory
                            .entity_equipment
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let current_equipped = equipment_guard.get(equippable.slot);
                        !current_equipped.are_items_and_components_equal(&held)
                    };
                    if should_change {
                        player.enqueue_equipment_change(equippable.slot, &held);

                        let inventory = player.inventory();
                        let mut equipment_guard = inventory
                            .entity_equipment
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let equip_item = equipment_guard
                            .equipment
                            .entry(equippable.slot.clone())
                            .or_insert_with(|| ItemStack::EMPTY.clone());
                        if equip_item.is_empty() {
                            *equip_item = held.clone();
                            held.decrement_unless_creative(player.gamemode.load(), 1);
                        } else {
                            let old_held = held.clone();
                            held = equip_item.clone();
                            *equip_item = old_held;
                        }
                        drop(equipment_guard);
                        player.inventory().set_stack_in_hand(hand, held.clone());
                    }
                }
            }
        }

        send_cancellable_blocking! {{
            server;
            event;
            'after: {
                server.item_registry.on_use(&stack_for_use, player, hand);
            }
        }}
    }

    /// The rules the Java attack handler checks before `Player::attack`: the `pvp` config, never
    /// oneself, never a dead player, `protect_creative`, and the held item's minimum attack
    /// charge.
    fn attack_allowed(
        player: &Arc<Player>,
        server: &Arc<Server>,
        world: &Arc<crate::world::World>,
        target: &Arc<dyn EntityBase>,
    ) -> bool {
        /// Vanilla `handleAttack` adds 5 ticks of attack strength before checking an item's
        /// `minimum_attack_charge`, as `ATTACK_CHARGE_TOLERANCE_TICKS` on the Java side.
        const ATTACK_CHARGE_TOLERANCE_TICKS: u32 = 5;
        let config = &server.advanced_config.pvp;
        let target_id = target.get_entity().entity_id;
        if target_id == player.entity_id() {
            return false;
        }
        if let Some(victim) = world.get_player_by_id(target_id) {
            if !config.enabled || victim.living_entity.health.load() <= 0.0 {
                return false;
            }
            if config.protect_creative && victim.gamemode.load() == GameMode::Creative {
                world.play_sound(
                    pumpkin_data::sound::Sound::EntityPlayerAttackNodamage,
                    pumpkin_data::sound::SoundCategory::Players,
                    &victim.position(),
                );
                return false;
            }
        }
        // Classic Bedrock combat has no charge, so no item needs one.
        !server.advanced_config.networking.bedrock.combat_cooldown
            || !player.cannot_attack_with_item(
                &player.inventory().held_item(),
                ATTACK_CHARGE_TOLERANCE_TICKS,
            )
    }
}
