//! Versioned control overrides use a separate slot from quest progress.
use engine::{
    save, Binding, BindingCapture, BindingProfile, GamepadState, InputMap, InputState, SaveMigrator,
};
use serde::{Deserialize, Serialize};
use winit::keyboard::KeyCode;

#[derive(Clone, Debug, Hash, PartialEq, Eq, Serialize, Deserialize)]
pub enum Action {
    Interact,
}

#[derive(Default, Serialize, Deserialize)]
struct Overrides {
    key: Option<String>,
    button: Option<String>,
}

pub struct Controls {
    pub map: InputMap<Action>,
    pub capture: Option<BindingCapture>,
    pub status: String,
    path: std::path::PathBuf,
    overrides: Overrides,
    writable: bool,
}
impl Controls {
    pub fn load(path: std::path::PathBuf) -> Self {
        let mut value = Self {
            map: Self::defaults(),
            capture: None,
            status: "Interact: E / Space / South".into(),
            path,
            overrides: Overrides::default(),
            writable: true,
        };
        match save::load_migrated::<Overrides>(&value.path, &SaveMigrator::new()) {
            Ok(overrides) => {
                if let Err(error) = value.apply(&overrides) {
                    value.status = error;
                    value.writable = false;
                } else {
                    value.status = format!(
                        "Interact: {} / {}",
                        overrides.key.as_deref().unwrap_or("E / Space"),
                        overrides.button.as_deref().unwrap_or("South")
                    );
                    value.overrides = overrides;
                }
            }
            Err(save::SaveError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                value.status = format!("Controls could not load: {e}");
                value.writable = false;
            }
        }
        value
    }
    fn defaults() -> InputMap<Action> {
        let mut map = InputMap::new();
        map.bind(Action::Interact, KeyCode::KeyE);
        map.bind(Action::Interact, KeyCode::Space);
        map.bind_gamepad_button(Action::Interact, engine::GamepadButton::South);
        map
    }
    fn apply(&mut self, overrides: &Overrides) -> Result<(), String> {
        let mut map = Self::defaults();
        let mut profile = map.profile().map_err(|e| e.to_string())?;
        let bindings = &mut profile.actions[0].1;
        if let Some(key) = &overrides.key {
            bindings.retain(|b| !matches!(b, Binding::Key(_)));
            bindings.push(Binding::Key(key.clone()));
        }
        if let Some(button) = &overrides.button {
            bindings.retain(|b| !matches!(b, Binding::Button(_)));
            bindings.push(Binding::Button(button.clone()));
        }
        map.apply_profile(&profile).map_err(|e| e.to_string())?;
        self.map = map;
        Ok(())
    }
    pub fn set(&mut self, binding: Binding) -> Result<(), String> {
        if !self.writable {
            return Err("Existing controls are unreadable; preserving the saved file".into());
        }
        let mut overrides = Overrides {
            key: self.overrides.key.clone(),
            button: self.overrides.button.clone(),
        };
        match binding {
            Binding::Key(name) => {
                let key = engine::key_from_name(&name).ok_or("Unknown key")?;
                if matches!(
                    key,
                    KeyCode::Escape
                        | KeyCode::F5
                        | KeyCode::F9
                        | KeyCode::Tab
                        | KeyCode::Enter
                        | KeyCode::ArrowLeft
                        | KeyCode::ArrowRight
                        | KeyCode::ArrowUp
                        | KeyCode::ArrowDown
                        | KeyCode::KeyW
                        | KeyCode::KeyA
                        | KeyCode::KeyS
                        | KeyCode::KeyD
                ) {
                    return Err("That key is reserved for movement, menus or saves".into());
                }
                overrides.key = Some(name);
            }
            Binding::Button(name) => overrides.button = Some(name),
            Binding::Axis { .. } => return Err("Axis capture is not supported".into()),
        }
        // Validate without publishing a half-applied change.
        let mut validation = Self::defaults();
        validation
            .apply_profile(&BindingProfile {
                actions: vec![(
                    Action::Interact,
                    vec![
                        overrides
                            .key
                            .clone()
                            .map(Binding::Key)
                            .unwrap_or(Binding::Key("KeyE".into())),
                        overrides
                            .button
                            .clone()
                            .map(Binding::Button)
                            .unwrap_or(Binding::Button("South".into())),
                    ],
                )],
            })
            .map_err(|e| e.to_string())?;
        save::save_versioned(&self.path, 0, &overrides).map_err(|e| e.to_string())?;
        self.apply(&overrides)?;
        self.overrides = overrides;
        self.status = format!(
            "Saved: {} / {}",
            self.overrides.key.as_deref().unwrap_or("E / Space"),
            self.overrides.button.as_deref().unwrap_or("South")
        );
        Ok(())
    }
    pub fn reset(&mut self) -> Result<(), String> {
        if !self.writable {
            return Err("Existing controls are unreadable; preserving the saved file".into());
        }
        save::save_versioned(&self.path, 0, &Overrides::default()).map_err(|e| e.to_string())?;
        self.overrides = Overrides::default();
        self.map = Self::defaults();
        self.capture = None;
        self.status = "Interact: E / Space / South (defaults)".into();
        Ok(())
    }
    pub fn poll(&mut self, input: &InputState, pads: &GamepadState) {
        if self.capture.is_none() {
            return;
        }
        if input.just_pressed(KeyCode::Escape) {
            self.capture = None;
            self.status = "Rebinding cancelled".into();
            return;
        }
        if let Some(binding) = self.capture.as_mut().and_then(|c| c.poll(input, pads)) {
            match self.set(binding) {
                Ok(()) => self.capture = None,
                Err(e) => self.status = e,
            }
        }
    }
}
pub fn path() -> std::path::PathBuf {
    save::save_path(super::SAVE_APP, "controls.ron")
}

fn pressed(key: KeyCode) -> InputState {
    let mut world = engine::World::new();
    world.insert_resource(InputState::default());
    engine::InputScript::new([(0, engine::InputAction::KeyDown(key))]).apply(&mut world);
    world.remove_resource::<InputState>().unwrap()
}

pub fn check_reload(path: std::path::PathBuf, phase: &str) -> Result<(), String> {
    let mut controls = Controls::load(path.clone());
    match phase {
        "write" => {
            controls.set(Binding::Key("KeyQ".into()))?;
            let mut capture = BindingCapture::new();
            let mut input = pressed(KeyCode::Enter);
            let pads = GamepadState::default();
            if capture.poll(&input, &pads).is_some() {
                return Err("opener captured".into());
            }
            input = InputState::default();
            capture.poll(&input, &pads);
            input = pressed(KeyCode::KeyR);
            if capture.poll(&input, &pads) != Some(Binding::Key("KeyR".into())) {
                return Err("fresh key not captured".into());
            }
            controls.capture = Some(BindingCapture::new());
            input = pressed(KeyCode::Escape);
            controls.poll(&input, &pads);
            if controls.capture.is_some() {
                return Err("cancel retained capture".into());
            }
        }
        "restore" => {
            let mut input = pressed(KeyCode::KeyE);
            if controls.map.just_pressed(&Action::Interact, &input) {
                return Err("old key still active".into());
            }
            input = pressed(KeyCode::KeyQ);
            if !controls.map.just_pressed(&Action::Interact, &input) {
                return Err("new key did not survive reload".into());
            }
            if controls.set(Binding::Key("KeyW".into())).is_ok() {
                return Err("movement conflict accepted".into());
            }
            controls.reset()?;
        }
        "reset" => {
            let input = pressed(KeyCode::KeyE);
            if !controls.map.just_pressed(&Action::Interact, &input) {
                return Err("reset did not persist".into());
            }
            save::delete(&path).map_err(|e| e.to_string())?;
        }
        _ => return Err("unknown controls phase".into()),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invalid_saved_override_is_reported_and_never_overwritten() {
        let path =
            std::env::temp_dir().join(format!("rpg-invalid-controls-{}.ron", std::process::id()));
        save::save_versioned(
            &path,
            0,
            &Overrides {
                key: Some("UnknownKey".into()),
                button: None,
            },
        )
        .unwrap();
        let before = std::fs::read(&path).unwrap();
        let mut controls = Controls::load(path.clone());
        assert!(!controls.status.is_empty());
        assert!(controls.set(Binding::Key("KeyQ".into())).is_err());
        assert!(controls.reset().is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        save::delete(&path).unwrap();
    }

    #[test]
    fn fresh_load_restores_overrides_and_reset() {
        let path = std::env::temp_dir().join(format!("rpg-controls-{}.ron", std::process::id()));
        for phase in ["write", "restore", "reset"] {
            check_reload(path.clone(), phase).unwrap();
        }
    }
}
