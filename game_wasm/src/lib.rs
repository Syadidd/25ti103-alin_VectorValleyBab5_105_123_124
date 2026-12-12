pub mod markov;

use markov::{advance, sample, stationary, Distribution, Transition};
use serde::Serialize;
use wasm_bindgen::prelude::*;

const ENEMY_TRANSITION: Transition = [[0.8, 0.3], [0.2, 0.7]];
// The weather states are clear, cloudy, and rain in that order.
const WEATHER_TRANSITION: Transition<3> =
    [[0.70, 0.25, 0.10], [0.25, 0.50, 0.35], [0.05, 0.25, 0.55]];
const WEATHER_STATES: [Distribution<3>; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
const ENEMY_ACTIONS: [Action; 2] = [Action::Attack, Action::Guard];

struct Combatant {
    max_hp: u8,
    attack: u8,
}

const STARTER_IDS: [u8; 2] = [0, 4];
const SLIMES: [Combatant; 5] = [
    Combatant {
        max_hp: 34,
        attack: 10,
    },
    Combatant {
        max_hp: 28,
        attack: 12,
    },
    Combatant {
        max_hp: 40,
        attack: 8,
    },
    Combatant {
        max_hp: 32,
        attack: 11,
    },
    Combatant {
        max_hp: 42,
        attack: 8,
    },
];

struct Encounter {
    enemy: Combatant,
    initial_probabilities: Distribution,
}

const ENCOUNTERS: [Encounter; 4] = [
    Encounter {
        enemy: Combatant {
            max_hp: 35,
            attack: 6,
        },
        initial_probabilities: [1.0, 0.0],
    },
    Encounter {
        enemy: Combatant {
            max_hp: 18,
            attack: 4,
        },
        initial_probabilities: [0.75, 0.25],
    },
    Encounter {
        enemy: Combatant {
            max_hp: 22,
            attack: 5,
        },
        initial_probabilities: [0.5, 0.5],
    },
    Encounter {
        enemy: Combatant {
            max_hp: 26,
            attack: 6,
        },
        initial_probabilities: [0.25, 0.75],
    },
];

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Idle,
    Ongoing,
    Win,
    Loss,
    Captured,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Attack,
    Guard,
    Capture,
}

struct Battle {
    encounter: u8,
    turn_no: u32,
    player_hp: u8,
    enemy_hp: u8,
    probabilities: Distribution,
    outcome: Outcome,
}

#[derive(Serialize)]
struct Turn {
    turn_no: u32,
    encounter: u8,
    action: Action,
    enemy_action: Action,
    player_hp: u8,
    enemy_hp: u8,
    outcome: Outcome,
}

#[derive(Serialize)]
struct Snapshot<'a> {
    weather: u8,
    catches: &'a [u8],
    starters: [u8; 2],
    active_slime: u8,
    encounter: Option<u8>,
    turn_no: u32,
    player_hp: u8,
    enemy_hp: u8,
    probabilities: Distribution,
    weather_probabilities: Distribution<3>,
    outcome: Outcome,
}

#[wasm_bindgen]
pub struct Game {
    seed: u32,
    weather: u8,
    weather_probabilities: Distribution<3>,
    catches: Vec<u8>,
    active_slime: u8,
    battle: Option<Battle>,
}

#[wasm_bindgen]
impl Game {
    /// Starters are separate from wild encounters and saved captures (IDs 1 to 3).
    /// Weather IDs 0, 1, and 2 mean clear, cloudy, and rain. Unknown IDs start clear.
    #[wasm_bindgen(constructor)]
    pub fn new(seed: u32, weather: u8, catches: Vec<u8>) -> Self {
        let weather = if weather <= 2 { weather } else { 0 };
        let mut owned = Vec::new();
        for id in catches {
            if (1..=3).contains(&id) && !owned.contains(&id) {
                owned.push(id);
            }
        }
        Self {
            seed,
            weather,
            weather_probabilities: WEATHER_STATES[usize::from(weather)],
            catches: owned,
            active_slime: 0,
            battle: None,
        }
    }

    /// Select a starter or a captured slime between encounters.
    pub fn select_slime(&mut self, id: u8) -> bool {
        if self.battle_in_progress() || !(STARTER_IDS.contains(&id) || self.catches.contains(&id)) {
            return false;
        }
        self.active_slime = id;
        true
    }

    /// Start a fresh encounter with full HP. Encounter 0 is the Trainer.
    pub fn begin(&mut self, encounter: u8) -> bool {
        let Some(spec) = ENCOUNTERS.get(usize::from(encounter)) else {
            return false;
        };
        if self.battle_in_progress() {
            return false;
        }
        self.battle = Some(Battle {
            encounter,
            turn_no: 0,
            player_hp: SLIMES[usize::from(self.active_slime)].max_hp,
            enemy_hp: spec.enemy.max_hp,
            probabilities: spec.initial_probabilities,
            outcome: Outcome::Ongoing,
        });
        true
    }

    /// Play one turn. The recorded enemy action is its sampled intent.
    /// A defeated or captured enemy does not deal damage on that turn.
    pub fn act(&mut self, action: &str) -> String {
        let action = match action {
            "attack" => Action::Attack,
            "guard" => Action::Guard,
            "capture" => Action::Capture,
            _ => return String::new(),
        };
        let Some(battle) = self.battle.as_mut() else {
            return String::new();
        };
        if battle.outcome != Outcome::Ongoing
            || (action == Action::Capture && battle.encounter == 0)
        {
            return String::new();
        }

        let enemy = &ENCOUNTERS[usize::from(battle.encounter)].enemy;
        let player = &SLIMES[usize::from(self.active_slime)];
        battle.turn_no += 1;
        battle.probabilities = advance(battle.probabilities, ENEMY_TRANSITION);
        let (enemy_state, next_seed) = sample(battle.probabilities, self.seed);
        self.seed = next_seed;
        let enemy_action = ENEMY_ACTIONS[enemy_state];

        if action == Action::Attack {
            battle.enemy_hp = battle
                .enemy_hp
                .saturating_sub(damage(player.attack, enemy_action));
        }
        if battle.enemy_hp == 0 {
            battle.outcome = Outcome::Win;
        } else if action == Action::Capture && battle.enemy_hp <= enemy.max_hp / 2 {
            if !self.catches.contains(&battle.encounter) {
                self.catches.push(battle.encounter);
            }
            battle.outcome = Outcome::Captured;
        } else if enemy_action == Action::Attack {
            battle.player_hp = battle
                .player_hp
                .saturating_sub(damage(enemy.attack, action));
            if battle.player_hp == 0 {
                battle.outcome = Outcome::Loss;
            }
        }

        serde_json::to_string(&Turn {
            turn_no: battle.turn_no,
            encounter: battle.encounter,
            action,
            enemy_action,
            player_hp: battle.player_hp,
            enemy_hp: battle.enemy_hp,
            outcome: battle.outcome,
        })
        .expect("turn is serializable")
    }

    /// Return to exploration after the encounter reaches a terminal state.
    pub fn leave_battle(&mut self) -> bool {
        if self.battle.is_none() || self.battle_in_progress() {
            return false;
        }
        self.battle = None;
        true
    }

    pub fn snapshot(&self) -> String {
        let battle = self.battle.as_ref();
        serde_json::to_string(&Snapshot {
            weather: self.weather,
            catches: &self.catches,
            starters: STARTER_IDS,
            active_slime: self.active_slime,
            encounter: battle.map(|battle| battle.encounter),
            turn_no: battle.map_or(0, |battle| battle.turn_no),
            player_hp: battle.map_or(SLIMES[usize::from(self.active_slime)].max_hp, |battle| {
                battle.player_hp
            }),
            enemy_hp: battle.map_or(0, |battle| battle.enemy_hp),
            probabilities: battle.map_or([0.0, 0.0], |battle| battle.probabilities),
            weather_probabilities: self.weather_probabilities,
            outcome: battle.map_or(Outcome::Idle, |battle| battle.outcome),
        })
        .expect("snapshot is serializable")
    }

    /// Return the enemy chain's stationary distribution in [attack, guard] order.
    pub fn stationary_probabilities(&self) -> Vec<f64> {
        stationary(ENEMY_TRANSITION).to_vec()
    }

    /// Advance from the current weather and retain the probabilities used for the draw.
    pub fn advance_weather(&mut self) -> u8 {
        let current = WEATHER_STATES[usize::from(self.weather)];
        self.weather_probabilities = advance(current, WEATHER_TRANSITION);
        let (weather, next_seed) = sample(self.weather_probabilities, self.seed);
        self.seed = next_seed;
        self.weather = weather as u8;
        self.weather
    }
}

impl Game {
    fn battle_in_progress(&self) -> bool {
        self.battle
            .as_ref()
            .is_some_and(|battle| battle.outcome == Outcome::Ongoing)
    }
}

fn damage(attack: u8, defense: Action) -> u8 {
    if defense == Action::Guard {
        attack.div_ceil(2)
    } else {
        attack
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn read(serialized: String) -> Value {
        serde_json::from_str(&serialized).expect("valid game JSON")
    }

    #[test]
    fn trainer_can_be_won_and_new_encounter_resets() {
        let mut game = Game::new(0, 0, vec![]);
        assert_eq!(read(game.snapshot())["encounter"], Value::Null);
        assert!(game.begin(0));
        let before = read(game.snapshot());
        assert!(!game.begin(4));
        assert!(!game.begin(1));
        assert!(!game.leave_battle());
        assert!(!game.select_slime(0));
        assert!(game.act("capture").is_empty());
        assert!(game.act("invalid").is_empty());
        assert_eq!(read(game.snapshot()), before);
        assert_eq!(before["probabilities"], json!([1.0, 0.0]));

        let first = read(game.act("attack"));
        assert_eq!(
            first,
            json!({
                "turn_no": 1, "encounter": 0, "action": "attack", "enemy_action": "attack",
                "player_hp": 28, "enemy_hp": 25, "outcome": "ongoing"
            })
        );
        assert_eq!(read(game.snapshot())["probabilities"], json!([0.8, 0.2]));
        for _ in 0..6 {
            if game.act("attack").is_empty() {
                break;
            }
        }
        assert_eq!(read(game.snapshot())["outcome"], "win");
        assert!(game.act("attack").is_empty());
        assert!(game.leave_battle());
        assert_eq!(read(game.snapshot())["encounter"], Value::Null);
        assert!(game.begin(0));
        assert_eq!(read(game.snapshot()), before);
    }

    #[test]
    fn two_starters_are_available_without_captures() {
        let mut game = Game::new(0, 0, vec![]);
        let initial = read(game.snapshot());
        assert_eq!(initial["starters"], json!([0, 4]));
        assert_eq!(initial["catches"], json!([]));
        assert!(!game.select_slime(1));
        assert!(game.select_slime(4));
        assert!(game.begin(0));
        let battle = read(game.snapshot());
        assert_eq!(battle["active_slime"], 4);
        assert_eq!(battle["player_hp"], 42);
        assert!(!game.select_slime(0));
    }

    #[test]
    fn enemy_samples_from_the_distribution_after_advancing() {
        let mut game = Game::new(1500, 0, vec![]);
        assert!(game.begin(0));
        assert_eq!(read(game.snapshot())["probabilities"], json!([1.0, 0.0]));
        let first = read(game.act("attack"));
        assert_eq!(first["enemy_action"], "guard");
        assert_eq!(first["enemy_hp"], 30);
        assert_eq!(read(game.snapshot())["probabilities"], json!([0.8, 0.2]));
        let equilibrium = game.stationary_probabilities();
        assert!((equilibrium[0] - 0.6).abs() < 1e-12);
        assert!((equilibrium[1] - 0.4).abs() < 1e-12);
    }

    #[test]
    fn guarding_halves_damage_but_can_still_lose() {
        let mut game = Game::new(0, 0, vec![]);
        assert!(game.begin(0));
        let first = read(game.act("guard"));
        assert_eq!(first["player_hp"], 31);
        assert_eq!(first["enemy_hp"], 35);
        for _ in 0..32 {
            if game.act("guard").is_empty() {
                break;
            }
        }
        let end = read(game.snapshot());
        assert_eq!(end["player_hp"], 0);
        assert_eq!(end["outcome"], "loss");
    }

    #[test]
    fn captures_half_hp_wild_and_can_use_it_in_next_encounter() {
        let mut game = Game::new(0, 0, vec![]);
        assert!(!game.select_slime(1));
        assert!(game.begin(1));
        let too_early = read(game.act("capture"));
        assert_eq!(too_early["turn_no"], 1);
        assert_eq!(too_early["outcome"], "ongoing");
        assert_eq!(read(game.act("attack"))["enemy_hp"], 8);
        let caught = read(game.act("capture"));
        assert_eq!(caught["outcome"], "captured");
        assert_eq!(caught["player_hp"], 26);
        assert_eq!(read(game.snapshot())["catches"], json!([1]));
        assert!(game.select_slime(1));
        assert!(game.begin(2));
        let next = read(game.snapshot());
        assert_eq!(next["active_slime"], 1);
        assert_eq!(next["player_hp"], 28);
        assert_eq!(next["enemy_hp"], 22);
        assert_eq!(next["probabilities"], json!([0.5, 0.5]));
    }

    #[test]
    fn weather_samples_from_the_current_state_and_catches_are_normalized() {
        let mut game = Game::new(0, 2, vec![0, 2, 2, 1, 4]);
        let initial = read(game.snapshot());
        assert_eq!(initial["catches"], json!([2, 1]));
        assert_eq!(initial["weather_probabilities"], json!([0.0, 0.0, 1.0]));
        assert_eq!(game.advance_weather(), 1);
        assert_eq!(
            read(game.snapshot())["weather_probabilities"],
            json!([0.10, 0.35, 0.55])
        );
        assert_eq!(game.advance_weather(), 1);
        assert_eq!(
            read(game.snapshot())["weather_probabilities"],
            json!([0.25, 0.50, 0.25])
        );
    }
}
