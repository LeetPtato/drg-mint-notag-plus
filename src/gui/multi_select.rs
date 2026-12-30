use std::collections::BTreeSet;

#[derive(Debug, Default, Clone)]
pub struct MultiSelectState {
    pub active: bool,
    pub selected_ids: BTreeSet<String>,
    pub anchor_id: Option<String>,
}

impl MultiSelectState {
    pub fn clear(&mut self) {
        self.selected_ids.clear();
        self.anchor_id = None;
    }

    pub fn toggle_mode(&mut self) {
        self.active = !self.active;
        if !self.active {
            self.clear();
        }
    }

    pub fn is_selected(&self, id: &str) -> bool {
        self.selected_ids.contains(id)
    }

    pub fn count(&self) -> usize {
        self.selected_ids.len()
    }

    pub fn toggle_one(&mut self, id: &str) {
        if !self.selected_ids.remove(id) {
            self.selected_ids.insert(id.to_string());
        }
        self.anchor_id = Some(id.to_string());
    }

    pub fn select_range(&mut self, visible_ids: &[String], target_id: &str) {
        let Some(target_idx) = visible_ids.iter().position(|x| x == target_id) else {
            self.toggle_one(target_id);
            return;
        };
        let anchor_idx = self
            .anchor_id
            .as_deref()
            .and_then(|a| visible_ids.iter().position(|x| x == a))
            .unwrap_or(target_idx);
        let (start, end) = if anchor_idx <= target_idx {
            (anchor_idx, target_idx)
        } else {
            (target_idx, anchor_idx)
        };
        for id in &visible_ids[start..=end] {
            self.selected_ids.insert(id.clone());
        }
        self.anchor_id = Some(target_id.to_string());
    }

    pub fn select_all(&mut self, visible_ids: &[String]) {
        self.active = true;
        for id in visible_ids {
            self.selected_ids.insert(id.clone());
        }
        self.anchor_id = visible_ids.last().cloned();
    }
}
