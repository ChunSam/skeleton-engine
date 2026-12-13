//! Scene save / load controls.

use super::*;

/// Scene save controls (path text field + Save/Load buttons + status messages).
///
/// Used in: docked right panel footer, overlay Inspector window.
#[cfg(not(target_arch = "wasm32"))]
pub(in crate::app) fn save_load_controls(
    ui: &mut egui::Ui,
    app: &mut App,
    entity_list: &[Entity],
    tag_map: &HashMap<Entity, String>,
) {
    ui.separator();
    ui.horizontal(|ui| {
        ui.label(tr("Path:", "경로:"));
        ui.add(egui::TextEdit::singleline(&mut app.editor.editor_save_path).desired_width(160.0));
        if ui.button(tr("📂 Load", "📂 불러오기")).clicked() {
            do_load_scene(app);
        }
        if ui.button(tr("💾 Save", "💾 저장")).clicked() {
            do_save_scene_with_list(app, entity_list, tag_map);
        }
    });
    if let Some(msg) = &app.editor.editor_save_status {
        ui.small(msg.as_str());
    }
    if let Some(msg) = &app.editor.editor_load_status {
        ui.small(msg.as_str());
    }
}

// ── Save / Load helpers ──────────────────────────────────────────────────────

/// Execute a scene save using the current `entity_list` and `tag_map`.
///
/// Uses a topological sort so parents appear before children in the RON output.
#[cfg(not(target_arch = "wasm32"))]
pub(in crate::app) fn do_save_scene_with_list(
    app: &mut App,
    entity_list: &[Entity],
    tag_map: &HashMap<Entity, String>,
) {
    let mut scene_def = crate::prefab::SceneDef::default();
    let sorted = crate::hierarchy::topological_sort_entities(entity_list, &app.world);
    let mut dropped_parent_links: u32 = 0;
    // Set when a component cannot be serialized: nothing is written, so the file keeps it.
    let mut failed_component: Option<String> = None;
    for &e in &sorted {
        let tag = app.world.get::<crate::prefab::Tag>(e).map(|t| t.0.clone());
        let transform = app.world.get::<crate::components::Transform>(e).cloned();
        let sprite = app.world.get::<crate::components::Sprite>(e).cloned();
        let parent_entity = app.world.get::<crate::hierarchy::Parent>(e).map(|p| p.0);
        let parent = parent_entity.and_then(|p| tag_map.get(&p)).cloned();
        // Warn when a parent exists but has no tag — the hierarchy link cannot
        // be represented in the RON format and will be silently lost on reload.
        if parent_entity.is_some() && parent.is_none() {
            let child_name = tag.as_deref().unwrap_or("(untagged)");
            log::warn!(
                "scene save: parent of '{}' has no Tag — parent link dropped (will not restore on load)",
                child_name
            );
            dropped_parent_links += 1;
        }
        let components = match app
            .world
            .resource::<crate::prefab::SerdeComponentRegistry>()
            .map(|r| r.try_serialize_entity(&app.world, e))
        {
            Some(Ok(components)) => components,
            Some(Err(err)) => {
                failed_component = Some(err);
                break;
            }
            None => Default::default(),
        };
        if tag.is_some() || transform.is_some() || sprite.is_some() || !components.is_empty() {
            scene_def.entities.push(crate::prefab::EntityDef {
                tag,
                transform,
                sprite,
                parent,
                components,
            });
        }
    }
    let count = scene_def.entities.len();
    let path = app.editor.editor_save_path.clone();
    let save_result = match failed_component {
        Some(err) => Err(crate::save::SaveError::Ron(err)),
        None => scene_def.save(std::path::Path::new(&path)),
    };
    // Surface the outcome as a toast (covers both the toolbar button and Ctrl+S).
    match &save_result {
        Ok(()) => app.push_editor_toast(
            format!("{} ({count})", tr("Scene saved", "씬 저장됨")),
            crate::app::editor::state::ToastKind::Success,
        ),
        Err(e) => app.push_editor_toast(
            format!("{}: {e}", tr("Save failed", "저장 실패")),
            crate::app::editor::state::ToastKind::Error,
        ),
    }
    app.editor.editor_save_status = match save_result {
        Ok(()) => {
            if dropped_parent_links > 0 {
                Some(format!(
                    "✓ {count} {} → {path} ({dropped_parent_links} {})",
                    tr("entities", "엔티티"),
                    tr(
                        "parent link(s) dropped: untagged parent",
                        "부모 링크 누락: 태그 없는 부모"
                    ),
                ))
            } else {
                Some(format!("✓ {count} {} → {path}", tr("entities", "엔티티")))
            }
        }
        Err(e) => Some(format!("✗ {e}")),
    };
    app.editor.editor_load_status = None;
}

/// Execute a scene save without an explicit entity list (queries the world).
///
/// Used by the toolbar "💾 Save" which runs before the entity list is built.
#[cfg(not(target_arch = "wasm32"))]
pub(in crate::app) fn do_save_scene(app: &mut App) {
    // Sorted, not raw: `World::entities()` is storage order, and `despawn` swap_removes into
    // the hole. Saving it verbatim meant deleting one entity reshuffled the rest, so a
    // one-entity change produced a whole-file RON diff.
    let entity_list: Vec<Entity> = app.world.entities_sorted();
    let tag_map: HashMap<Entity, String> = app
        .world
        .query::<Tag>()
        .map(|(e, t)| (e, t.0.clone()))
        .collect();
    do_save_scene_with_list(app, &entity_list, &tag_map);
}

/// Execute a scene load from `editor.editor_save_path`.
#[cfg(not(target_arch = "wasm32"))]
pub(in crate::app) fn do_load_scene(app: &mut App) {
    let path_str = app.editor.editor_save_path.clone();
    let path = std::path::Path::new(&path_str);
    match crate::prefab::SceneDef::load(path) {
        Ok(scene_def) => {
            // Despawn ALL current entities before loading so that UiNode-only
            // entities (menus/HUD without a Transform) don't accumulate on reload.
            let to_remove: Vec<Entity> = app.world.entities().to_vec();
            // The replaced scene's rigid bodies and tile colliders live in `PhysicsWorld`, which
            // this path keeps — a Replace drops it with the World, a Load does not — so they
            // have to be released by hand or they stay behind as invisible colliders (v0.156.8).
            for e in &to_remove {
                crate::physics::release_physics(&mut app.world, *e);
            }
            for e in to_remove {
                app.world.despawn(e);
            }
            app.editor.inspector_selected = None;
            app.editor.selected_entities.clear();
            // Every `EditorCmd` stores raw `Entity` handles from the scene being replaced.
            // Generation checks make most of them harmless no-ops, but `DeleteEntity`'s undo
            // calls `spawn_entity_def` unconditionally — it is *meant* to resurrect a dead
            // entity — so one Ctrl+Z after a load injects an entity from the previous scene
            // into this one, silently, and the next save writes it to disk. `App::reset_scene`
            // has cleared the history for exactly this reason since it was written; this path
            // despawns and respawns the world itself and so never reached that code.
            app.editor.cmd_history.clear();
            let count = scene_def.entities.len();
            crate::prefab::spawn_scene_def(&mut app.world, &scene_def);
            app.editor.editor_load_status = Some(format!(
                "✓ {count} {} ← {path_str}",
                tr("entities", "엔티티")
            ));
            app.editor.editor_save_status = None;
        }
        Err(e) => {
            app.editor.editor_load_status = Some(format!("✗ {e}"));
        }
    }
}

// reflect_value_editor is defined in super (ui/mod.rs) without a cfg gate,
// so both native and wasm can call it.  docked.rs calls it via `super::reflect_value_editor`
// through `use super::*` at the top of this file.

#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests {
    use crate::app::editor::EditorCmd;
    use crate::app::App;
    use crate::ecs::Entity;
    use crate::prefab::Tag;

    /// Stage the editor's "delete an entity" state: a `DeleteEntity` command on the undo
    /// stack whose entity is already despawned. Returns the app and the tag it can restore.
    fn app_with_a_pending_delete() -> App {
        let mut app = App::new();
        let e = app.world.spawn();
        app.world.add_component(e, Tag("FromOldScene".into()));
        app.world
            .add_component(e, crate::components::Transform::default());
        let def = crate::app::editor::prefab::entity_to_def(&app.world, e).expect("def");
        app.editor.cmd_history.push(EditorCmd::DeleteEntity {
            entities: None,
            defs: vec![(def, None)],
        });
        app.world.despawn(e);
        app
    }

    fn tags(app: &App) -> Vec<String> {
        let mut v: Vec<String> = app.world.query::<Tag>().map(|(_, t)| t.0.clone()).collect();
        v.sort();
        v
    }

    fn write_scene(path: &str, tag: &str) {
        let mut def = crate::prefab::SceneDef::default();
        def.entities.push(crate::prefab::EntityDef {
            tag: Some(tag.into()),
            transform: Some(crate::components::Transform::default()),
            ..Default::default()
        });
        def.save(std::path::Path::new(path)).expect("write scene");
    }

    /// A Load keeps `PhysicsWorld` (only a Replace drops it with the World), so the replaced
    /// scene's rapier bodies had to be released by hand and were not: every one stayed behind
    /// as an invisible collider. Ten of them here — a dynamic body and a synced 3×3 tilemap.
    #[test]
    fn loading_a_scene_releases_the_old_scenes_physics() {
        use crate::physics::{PhysicsBody, PhysicsWorld, SolidTiles, TilemapColliders};
        let dir = std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".into());
        let path = format!("{dir}/load_releases_physics_{}.ron", std::process::id());
        write_scene(&path, "FromNewScene");

        let mut app = App::new();
        app.world
            .insert_resource(PhysicsWorld::new(glam::Vec2::ZERO));
        let bodies = |app: &App| {
            app.world
                .resource::<PhysicsWorld>()
                .unwrap()
                .rigid_body_set
                .len()
        };
        let baseline = bodies(&app);
        let body = app.world.spawn();
        let (rb, col) = app
            .world
            .resource_mut::<PhysicsWorld>()
            .unwrap()
            .add_dynamic_box(glam::Vec2::ZERO, 8.0, 8.0, true);
        app.world.add_component(
            body,
            PhysicsBody {
                rigid_body_handle: rb,
                collider_handle: col,
            },
        );
        let map = app.world.spawn();
        app.world.add_component(
            map,
            crate::tilemap::Tilemap::new(
                crate::tilemap::TilemapAtlas::new("", 1, 1),
                vec![vec![1u32; 3]; 3],
                32.0,
                glam::Vec2::ZERO,
            ),
        );
        app.world
            .add_component(map, TilemapColliders::new(32.0, SolidTiles::NonZero));
        assert!(crate::physics::sync_tilemap_entity_colliders(
            &mut app.world,
            map
        ));
        assert_eq!(
            bodies(&app),
            baseline + 10,
            "precondition: the scene about to be replaced owns ten rapier bodies"
        );

        app.editor.editor_save_path = path.clone();
        super::do_load_scene(&mut app);
        let _ = std::fs::remove_file(&path);

        assert_eq!(
            tags(&app),
            vec!["FromNewScene".to_string()],
            "the scene was replaced"
        );
        assert_eq!(
            bodies(&app),
            baseline,
            "every rapier body the replaced scene owned must go with it"
        );
    }

    /// Loading a scene must drop the undo history, or Ctrl+Z resurrects an entity from the
    /// scene that was just replaced.
    ///
    /// `DeleteEntity`'s undo calls `spawn_entity_def` unconditionally — resurrecting a dead
    /// entity is its whole job — so generation checks cannot save this one the way they save
    /// `MoveEntity` and friends. Before the fix this test observed
    /// `["FromNewScene", "FromOldScene"]` after a single undo.
    #[test]
    fn loading_a_scene_drops_the_undo_history() {
        let dir = std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".into());
        let path = format!("{dir}/load_drops_history_{}.ron", std::process::id());
        write_scene(&path, "FromNewScene");

        let mut app = app_with_a_pending_delete();
        assert_eq!(
            app.editor.cmd_history.undo_len(),
            1,
            "precondition: the history must hold a replayable command, or this test proves \
             nothing about clearing it"
        );

        app.editor.editor_save_path = path.clone();
        super::do_load_scene(&mut app);
        assert_eq!(
            tags(&app),
            vec!["FromNewScene".to_string()],
            "the load itself must replace the world"
        );

        let mut sel: Option<Entity> = app.editor.inspector_selected;
        app.editor.cmd_history.undo(&mut app.world, &mut sel);
        assert_eq!(
            tags(&app),
            vec!["FromNewScene".to_string()],
            "Ctrl+Z after a load resurrected an entity from the replaced scene"
        );

        let _ = std::fs::remove_file(&path);
    }

    #[derive(Clone, serde::Deserialize)]
    struct Unsaveable;
    impl serde::Serialize for Unsaveable {
        fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
            Err(serde::ser::Error::custom("cannot serialize"))
        }
    }

    /// Copy, duplicate and delete must refuse — and say so — rather than go on without a
    /// component that cannot be serialized.
    #[test]
    fn a_component_that_fails_to_serialize_blocks_copy_duplicate_and_delete() {
        let mut app = App::new();
        app.register_serde_component::<Unsaveable>("Unsaveable", None);
        let parent = app.world.spawn();
        app.world.add_component(parent, Tag("parent".into()));
        let child = app.world.spawn();
        app.world.add_component(child, Tag("child".into()));
        app.world.add_component(child, Unsaveable);
        crate::hierarchy::reparent(&mut app.world, child, Some(parent));
        let fine = app.world.spawn();
        app.world.add_component(fine, Tag("fine".into()));

        let errors = |app: &App| {
            app.editor
                .toasts
                .iter()
                .filter(|t| t.message.contains("Unsaveable"))
                .count()
        };

        app.editor.selected_entities = vec![fine];
        app.editor_copy_selection();
        app.editor.selected_entities = vec![fine, child];
        app.editor_copy_selection();
        let clipboard: Vec<_> = app
            .editor
            .copy_clipboard
            .iter()
            .map(|d| d.tag.clone())
            .collect();
        assert_eq!(clipboard, vec![Some("fine".to_string())], "copy went ahead");
        assert_eq!(errors(&app), 1);

        app.editor_duplicate_selection();
        assert_eq!(app.world.query::<Tag>().count(), 3, "duplicate went ahead");
        assert_eq!(errors(&app), 2);

        // Selecting the parent must be refused too: the child goes with it.
        app.editor.selected_entities = vec![fine, parent];
        app.editor_delete_selection();
        assert!(
            [parent, child, fine].iter().all(|&e| app.world.is_alive(e)),
            "delete went ahead"
        );
        assert_eq!(app.editor.selected_entities, vec![fine, parent]);
        assert_eq!(
            app.editor.cmd_history.undo_len(),
            0,
            "something was recorded"
        );
        assert_eq!(errors(&app), 3);
    }

    /// Serializes until call number `fail_at` (counted on this instance); `0` never fails.
    #[derive(Clone, Default, serde::Deserialize)]
    #[serde(default)]
    struct FailsFrom {
        #[serde(skip)]
        calls: std::sync::Arc<std::sync::atomic::AtomicU32>,
        #[serde(skip)]
        fail_at: u32,
    }
    impl serde::Serialize for FailsFrom {
        fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            let call = 1 + self
                .calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if self.fail_at != 0 && call >= self.fail_at {
                return Err(serde::ser::Error::custom("cannot serialize"));
            }
            use serde::ser::SerializeStruct;
            s.serialize_struct("FailsFrom", 0)?.end()
        }
    }

    fn two_entities(app: &mut App) -> [Entity; 2] {
        ["a", "b"].map(|name| {
            let e = app.world.spawn();
            app.world.add_component(e, Tag(name.into()));
            e
        })
    }

    /// A delete serializes each entity once, so it cannot fail half way through.
    #[test]
    fn a_multi_delete_serializes_once_and_is_all_or_nothing() {
        let mut app = App::new();
        app.register_serde_component::<FailsFrom>("FailsFrom", None);
        let [a, b] = two_entities(&mut app);
        app.world.add_component(
            b,
            FailsFrom {
                fail_at: 2,
                ..Default::default()
            },
        );
        app.editor.selected_entities = vec![a, b];
        app.editor_delete_selection();
        assert!(
            !app.world.is_alive(a) && !app.world.is_alive(b),
            "partial delete: a alive {}, b alive {}",
            app.world.is_alive(a),
            app.world.is_alive(b)
        );

        // One entity failing cancels the whole delete, with only that toast.
        let [a, b] = two_entities(&mut app);
        app.world.add_component(
            b,
            FailsFrom {
                fail_at: 1,
                ..Default::default()
            },
        );
        app.editor.toasts.clear();
        let undo = app.editor.cmd_history.undo_len();
        app.editor.selected_entities = vec![a, b];
        app.editor_delete_selection();
        assert!(app.world.is_alive(a) && app.world.is_alive(b));
        assert_eq!(app.editor.cmd_history.undo_len(), undo);
        assert_eq!(app.editor.toasts.len(), 1);
    }

    /// A duplicate whose redo def cannot be captured is taken back.
    #[test]
    fn a_duplicate_that_cannot_be_recorded_is_cancelled() {
        fn poisoned(world: &mut crate::ecs::World, e: Entity) {
            // Only the deserialized copy goes through here.
            if let Some(c) = world.get_mut::<FailsFrom>(e) {
                c.fail_at = 1;
            }
        }
        let mut app = App::new();
        app.register_serde_component::<FailsFrom>("FailsFrom", Some(Box::new(poisoned)));
        let [a, b] = two_entities(&mut app);
        app.world.add_component(b, FailsFrom::default());
        app.editor.selected_entities = vec![a, b];
        app.editor_duplicate_selection();
        assert_eq!(app.world.query::<Tag>().count(), 2, "a clone was left");
        assert_eq!(app.editor.cmd_history.undo_len(), 0);
        assert_eq!(app.editor.selected_entities, vec![a, b]);
        assert_eq!(app.editor.toasts.len(), 1);
    }

    /// Cancelling a duplicate also removes the physics its clone had already built.
    #[test]
    fn a_cancelled_duplicate_leaves_no_physics_body() {
        use crate::physics::{PhysicsBody, PhysicsWorld};
        fn with_body(world: &mut crate::ecs::World, e: Entity) {
            if let Some(c) = world.get_mut::<FailsFrom>(e) {
                c.fail_at = 1;
            }
            let (rb, col) = world
                .resource_mut::<PhysicsWorld>()
                .unwrap()
                .add_dynamic_box(glam::Vec2::ZERO, 8.0, 8.0, true);
            world.add_component(
                e,
                PhysicsBody {
                    rigid_body_handle: rb,
                    collider_handle: col,
                },
            );
        }
        let mut app = App::new();
        app.world
            .insert_resource(PhysicsWorld::new(glam::Vec2::ZERO));
        app.register_serde_component::<FailsFrom>("FailsFrom", Some(Box::new(with_body)));
        let [a, _] = two_entities(&mut app);
        app.world.add_component(a, FailsFrom::default());
        app.editor.selected_entities = vec![a];
        app.editor_duplicate_selection();
        assert_eq!(app.world.query::<Tag>().count(), 2, "a clone was left");
        let physics = app.world.resource::<PhysicsWorld>().unwrap();
        assert_eq!(physics.rigid_body_set.len(), 0, "the clone's body stayed");
    }

    /// Deleting below a damaged (cyclic) hierarchy still finishes.
    #[test]
    fn deleting_below_a_parent_cycle_finishes() {
        crate::test_util::bounded(
            module_path!(),
            "deleting_below_a_parent_cycle_finishes",
            || {
                use crate::hierarchy::Parent;
                let mut app = App::new();
                let [a, b] = two_entities(&mut app);
                app.world.add_component(a, Parent(b));
                app.world.add_component(b, Parent(a));
                let c = app.world.spawn();
                app.world.add_component(c, Parent(a));
                app.editor.selected_entities = vec![c];
                app.editor_delete_selection();
                assert!(!app.world.is_alive(c));
                assert!(app.world.is_alive(a) && app.world.is_alive(b));
            },
        );
    }

    /// Copying a component that cannot be serialized says so and leaves nothing to paste.
    #[test]
    fn a_failed_component_copy_empties_the_clipboard_and_toasts() {
        let mut app = App::new();
        app.register_serde_component::<FailsFrom>("FailsFrom", None);
        app.register_serde_component::<Unsaveable>("Unsaveable", None);
        let [a, _] = two_entities(&mut app);
        app.world.add_component(a, FailsFrom::default());
        app.world.add_component(a, Unsaveable);
        app.copy_component(a, "FailsFrom");
        assert!(app.editor.component_clipboard.is_some());
        app.copy_component(a, "Unsaveable");
        assert!(app.editor.component_clipboard.is_none(), "old value kept");
        assert_eq!(app.editor.toasts.len(), 1);
    }

    /// A component the registry cannot serialize must fail the scene and prefab saves and leave
    /// the files as they were, not be written out without it.
    #[test]
    fn a_component_that_fails_to_serialize_fails_the_save() {
        let dir = std::env::temp_dir();
        let scene = dir.join(format!("save_fails_scene_{}.ron", std::process::id()));
        let prefab = dir.join(format!("save_fails_prefab_{}.ron", std::process::id()));
        std::fs::write(&scene, "previous scene").unwrap();
        std::fs::write(&prefab, "previous prefab").unwrap();

        let mut app = App::new();
        app.register_serde_component::<Unsaveable>("Unsaveable", None);
        let e = app.world.spawn();
        app.world.add_component(e, Tag("hero".into()));
        app.world.add_component(e, Unsaveable);

        app.editor.editor_save_path = scene.to_string_lossy().to_string();
        super::do_save_scene(&mut app);
        app.save_selected_as_prefab(e, &prefab.to_string_lossy());
        let scene_after = std::fs::read_to_string(&scene).unwrap();
        let prefab_after = std::fs::read_to_string(&prefab).unwrap();
        let _ = std::fs::remove_file(&scene);
        let _ = std::fs::remove_file(&prefab);

        assert_eq!(scene_after, "previous scene");
        assert_eq!(prefab_after, "previous prefab");
        for status in [&app.editor.editor_save_status, &app.editor.prefab_status] {
            let status = status.as_deref().unwrap_or_default();
            assert!(status.contains("Unsaveable"), "got {status:?}");
        }
    }

    static SERIALIZE_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    #[derive(Clone, serde::Deserialize)]
    struct SaveableOnce;
    impl serde::Serialize for SaveableOnce {
        fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            if SERIALIZE_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                s.serialize_unit()
            } else {
                Err(serde::ser::Error::custom("only the first call works"))
            }
        }
    }

    /// The prefab is written from the values that passed the check, not from a second
    /// serialization that could fail and silently leave the component out.
    #[test]
    fn a_prefab_save_writes_the_components_it_checked() {
        let path = std::env::temp_dir().join(format!("prefab_once_{}.ron", std::process::id()));
        let mut app = App::new();
        app.register_serde_component::<SaveableOnce>("SaveableOnce", None);
        let e = app.world.spawn();
        app.world.add_component(e, SaveableOnce);

        app.save_selected_as_prefab(e, &path.to_string_lossy());
        let written = std::fs::read_to_string(&path).unwrap_or_default();
        let _ = std::fs::remove_file(&path);

        assert!(written.contains("SaveableOnce"), "got {written:?}");
    }

    /// Control: the same staged command DOES restore its entity when no load intervenes.
    ///
    /// Without this, the assertion above would also pass if `DeleteEntity` undo had simply
    /// stopped working — "nothing was resurrected" would be indistinguishable from "undo is
    /// broken".
    #[test]
    fn control_pending_delete_still_undoes_without_a_load() {
        let mut app = app_with_a_pending_delete();
        let mut sel: Option<Entity> = None;
        app.editor.cmd_history.undo(&mut app.world, &mut sel);
        assert_eq!(
            tags(&app),
            vec!["FromOldScene".to_string()],
            "control: with no scene load in between, undo must bring the entity back — \
             otherwise the sibling test is vacuous"
        );
    }
}
