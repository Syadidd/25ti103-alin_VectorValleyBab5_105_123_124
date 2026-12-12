ALTER TABLE player_saves ADD COLUMN current_weather INTEGER NOT NULL DEFAULT 0
    CHECK (current_weather BETWEEN 0 AND 2);

CREATE TABLE player_catches (
    user_id INTEGER NOT NULL REFERENCES player_saves(user_id) ON DELETE CASCADE,
    catch_id INTEGER NOT NULL CHECK (catch_id BETWEEN 1 AND 3),
    PRIMARY KEY (user_id, catch_id)
);

CREATE TABLE battle_logs (
    id INTEGER PRIMARY KEY,
    user_id INTEGER NOT NULL REFERENCES player_saves(user_id) ON DELETE CASCADE,
    battle_id TEXT NOT NULL CHECK (length(battle_id) > 0),
    turn_no INTEGER NOT NULL CHECK (turn_no > 0),
    encounter INTEGER NOT NULL CHECK (encounter BETWEEN 0 AND 3),
    action TEXT NOT NULL CHECK (length(action) > 0),
    enemy_action TEXT NOT NULL CHECK (length(enemy_action) > 0),
    player_hp INTEGER NOT NULL CHECK (player_hp >= 0),
    enemy_hp INTEGER NOT NULL CHECK (enemy_hp >= 0),
    outcome TEXT NOT NULL CHECK (length(outcome) > 0),
    UNIQUE (user_id, battle_id, turn_no)
);

CREATE INDEX battle_logs_user_order ON battle_logs (user_id, id);
