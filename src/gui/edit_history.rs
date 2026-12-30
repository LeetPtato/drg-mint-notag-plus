use std::collections::VecDeque;

use mint_lib::GameMode;

use crate::state::config::ConfigWrapper;
use crate::state::{ModData_v0_2_0 as ModData, VersionAnnotatedModData};

const MAX_HISTORY: usize = 64;

#[derive(Default)]
struct GameHistory {
    undo: VecDeque<ModData>,
    redo: VecDeque<ModData>,
}

#[derive(Default)]
pub struct ModEditHistory {
    drg: GameHistory,
    rc: GameHistory,
}

impl ModEditHistory {
    fn bucket(&self, game: GameMode) -> &GameHistory {
        match game {
            GameMode::Drg => &self.drg,
            GameMode::RogueCore => &self.rc,
        }
    }

    fn bucket_mut(&mut self, game: GameMode) -> &mut GameHistory {
        match game {
            GameMode::Drg => &mut self.drg,
            GameMode::RogueCore => &mut self.rc,
        }
    }

    pub fn record_snapshot(&mut self, game: GameMode, snapshot: &ModData) {
        let bucket = self.bucket_mut(game);
        if bucket.undo.len() >= MAX_HISTORY {
            bucket.undo.pop_front();
        }
        bucket.undo.push_back(snapshot.clone());
        bucket.redo.clear();
    }

    pub fn can_undo(&self, game: GameMode) -> bool {
        !self.bucket(game).undo.is_empty()
    }

    pub fn can_redo(&self, game: GameMode) -> bool {
        !self.bucket(game).redo.is_empty()
    }

    pub fn undo(
        &mut self,
        game: GameMode,
        target: &mut ConfigWrapper<VersionAnnotatedModData>,
    ) -> bool {
        let bucket = self.bucket_mut(game);
        let Some(prev) = bucket.undo.pop_back() else {
            return false;
        };
        let current: ModData = (**target).clone();
        if bucket.redo.len() >= MAX_HISTORY {
            bucket.redo.pop_front();
        }
        bucket.redo.push_back(current);
        ***target = prev;
        let _ = target.save();
        true
    }

    pub fn redo(
        &mut self,
        game: GameMode,
        target: &mut ConfigWrapper<VersionAnnotatedModData>,
    ) -> bool {
        let bucket = self.bucket_mut(game);
        let Some(next) = bucket.redo.pop_back() else {
            return false;
        };
        let current: ModData = (**target).clone();
        if bucket.undo.len() >= MAX_HISTORY {
            bucket.undo.pop_front();
        }
        bucket.undo.push_back(current);
        ***target = next;
        let _ = target.save();
        true
    }

    #[allow(dead_code)]
    pub fn clear_game(&mut self, game: GameMode) {
        let bucket = self.bucket_mut(game);
        bucket.undo.clear();
        bucket.redo.clear();
    }
}
