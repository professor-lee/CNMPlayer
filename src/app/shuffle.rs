//! 随机播放序列：一轮内每首歌只出现一次，“上一首”沿真实播放历史回退。
//!
//! 序列按歌曲 id 记账而不是按队列下标，所以分页追加、漫游裁剪前缀等改动
//! 队列的路径不需要逐个通知；只在队列结构发生变化时重新对账：
//! 移出队列的歌从历史和待播中删去，新加入的歌单独洗牌后排在本轮剩余曲目之后。

use super::playback_controller::PlaybackQueue;
use crate::data::playback_session::PlaybackShuffleState;
use std::collections::HashMap;
use std::hash::BuildHasher;
use std::hash::RandomState;

/// 历史只用于“上一首”回退，长度设上限避免长时间随机播放无限增长。
const HISTORY_LIMIT: usize = 1024;

pub(super) struct ShuffleOrder {
    /// 序列认定的当前歌曲；与队列当前项不同说明用户直接点播了别的歌。
    current: Option<String>,
    /// 已播放的歌，末尾为最近一首（不含 `current`）。
    history: Vec<String>,
    /// 本轮待播的歌，末尾为下一首。
    upcoming: Vec<String>,
    /// 本轮已经排过的歌（已播 + 待播 + 当前）；不在其中的队列歌曲视为新加入。
    round: HashMap<String, usize>,
    rows_revision: Option<u64>,
    rng: SplitMix64,
}

impl ShuffleOrder {
    pub(super) fn new() -> Self {
        Self::with_seed(RandomState::new().hash_one(0u64))
    }

    pub(super) fn with_seed(seed: u64) -> Self {
        Self {
            current: None,
            history: Vec::new(),
            upcoming: Vec::new(),
            round: HashMap::new(),
            rows_revision: None,
            rng: SplitMix64(seed),
        }
    }

    /// 换队列、清空队列或切换播放模式时丢弃旧序列与历史。
    pub(super) fn reset(&mut self) {
        self.current = None;
        self.history.clear();
        self.upcoming.clear();
        self.round.clear();
        self.rows_revision = None;
    }

    /// 播放记忆用的洗牌进度；`current` 由记忆里的当前曲恢复。
    pub(super) fn snapshot(&self) -> PlaybackShuffleState {
        let mut round: Vec<String> = self.round.keys().cloned().collect();
        round.sort_unstable();
        PlaybackShuffleState {
            history: self.history.clone(),
            upcoming: self.upcoming.clone(),
            round,
        }
    }

    /// 恢复播放记忆里的洗牌进度；下次对账时以队列当前曲为准。
    pub(super) fn restore(&mut self, state: PlaybackShuffleState) {
        self.reset();
        let skip = state.history.len().saturating_sub(HISTORY_LIMIT);
        self.history = state.history.into_iter().skip(skip).collect();
        // 待播必须算在本轮内，否则对账会把它们当作新歌再排一次。
        // 存档不持久化下标；第一次 sync 按恢复后的队列重新建立映射。
        self.round.extend(
            state
                .round
                .into_iter()
                .chain(state.upcoming.iter().cloned())
                .map(|id| (id, 0)),
        );
        self.upcoming = state.upcoming;
    }

    /// 本轮下一首；本轮播完后重新洗一轮。队列只有一首时重播当前曲。
    pub(super) fn next(&mut self, queue: &PlaybackQueue, current: Option<usize>) -> Option<usize> {
        self.sync(queue, current);
        if queue.is_empty() {
            return None;
        }
        if self.upcoming.is_empty() {
            self.start_round(queue);
        }
        let Some(id) = self.upcoming.pop() else {
            return current.filter(|&index| index < queue.len());
        };
        if let Some(previous) = self.current.replace(id) {
            self.push_history(previous);
        }
        self.current
            .as_ref()
            .and_then(|id| self.round.get(id).copied())
    }

    /// 回到上一首实际播放过的歌；没有历史时返回 `None`（与顺序播放在首曲时一致）。
    /// 被回退的当前曲放回待播末尾，再按下一首会回到它。
    pub(super) fn previous(
        &mut self,
        queue: &PlaybackQueue,
        current: Option<usize>,
    ) -> Option<usize> {
        self.sync(queue, current);
        let id = self.history.pop()?;
        let index = *self.round.get(&id)?;
        if let Some(now) = self.current.replace(id) {
            self.upcoming.push(now);
        }
        Some(index)
    }

    /// 同一份队列只检查直接点播；按 ID 保留分页前的顺序和漫游裁剪后的历史。
    pub(super) fn sync(&mut self, queue: &PlaybackQueue, current: Option<usize>) {
        let current_id = current
            .and_then(|i| queue.get(i))
            .map(|track| track.song_id.as_str());
        if self.rows_revision != Some(queue.rows_revision()) {
            let mut positions = HashMap::with_capacity(queue.len());
            let mut added = Vec::new();
            for (index, track) in queue.iter().enumerate() {
                let id = &track.song_id;
                // 旧的线性查找返回首个同名 ID；重复项不得覆盖该下标。
                if positions.contains_key(id) {
                    continue;
                }
                if !self.round.contains_key(id) && current_id != Some(id) {
                    added.push(id.clone());
                }
                positions.insert(id.clone(), index);
            }
            self.round = positions;
            self.rows_revision = Some(queue.rows_revision());
            self.history.retain(|id| self.round.contains_key(id));
            self.upcoming.retain(|id| self.round.contains_key(id));
            self.shuffle(&mut added);
            // 待播从末尾取，新加入的歌排在本轮已有曲目之后。
            self.upcoming.splice(0..0, added);
        }
        if self.current.as_deref() != current_id {
            if let Some(previous) = self.current.take()
                && self.round.contains_key(&previous)
            {
                self.push_history(previous);
            }
            if let Some(id) = current_id {
                self.upcoming.retain(|upcoming| upcoming != id);
            }
            self.current = current_id.map(str::to_string);
        }
    }

    pub(super) fn remaining(&self) -> usize {
        self.upcoming.len()
    }

    pub(super) fn round_exhausted(
        &mut self,
        queue: &PlaybackQueue,
        current: Option<usize>,
    ) -> bool {
        self.sync(queue, current);
        self.upcoming.is_empty()
    }

    fn shuffle(&mut self, ids: &mut [String]) {
        for i in (1..ids.len()).rev() {
            let j = self.rng.below(i + 1);
            ids.swap(i, j);
        }
    }

    fn start_round(&mut self, queue: &PlaybackQueue) {
        for (index, track) in queue.iter().enumerate() {
            if self.round.get(&track.song_id) == Some(&index)
                && self.current.as_deref() != Some(track.song_id.as_str())
            {
                self.upcoming.push(track.song_id.clone());
            }
        }
        let mut upcoming = std::mem::take(&mut self.upcoming);
        self.shuffle(&mut upcoming);
        self.upcoming = upcoming;
    }

    fn push_history(&mut self, id: String) {
        if self.history.len() == HISTORY_LIMIT {
            self.history.remove(0);
        }
        self.history.push(id);
    }
}

struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// `0..n` 内的均匀整数（`n` 远小于 2^64，取模偏差可忽略）。
    fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }
}

#[cfg(test)]
mod tests;
