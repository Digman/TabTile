//! 恢复记录：每个窗口第一次被本程序调整前的矩形与最大化状态，只保存在内存中。

use std::collections::VecDeque;

use crate::geometry::Rect;
use crate::repeat::WindowKey;

/// 记录的上限；超出时淘汰最早插入的一条。
const CAPACITY: usize = 512;

/// 一个窗口被调整前的状态。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Saved {
    pub rect: Rect,
    pub maximized: bool,
}

/// 按插入顺序保存的恢复记录。
#[derive(Debug, Default)]
pub struct RestoreMemory {
    entries: VecDeque<(WindowKey, Saved)>,
}

impl RestoreMemory {
    /// 新建空的记录表。
    pub fn new() -> Self {
        Self::default()
    }

    /// 该窗口还没有记录时写入；已有记录时保持第一次的值。
    pub fn remember_if_absent(&mut self, key: WindowKey, saved: Saved) {
        if self.get(key).is_some() {
            return;
        }
        self.entries.push_back((key, saved));
        if self.entries.len() > CAPACITY {
            self.entries.pop_front();
        }
    }

    /// 读取某个窗口的记录，不移除。
    pub fn get(&self, key: WindowKey) -> Option<Saved> {
        self.entries
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, s)| *s)
    }

    /// 移除某个窗口的记录（“恢复”成功之后调用）。
    pub fn remove(&mut self, key: WindowKey) {
        self.entries.retain(|(k, _)| *k != key);
    }

    /// 当前记录条数。
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 是否没有任何记录。
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::Rect;

    fn saved(x: i32) -> Saved {
        Saved {
            rect: Rect {
                x,
                y: 0,
                w: 10,
                h: 10,
            },
            maximized: false,
        }
    }

    #[test]
    fn restore_memory_first_wins_and_caps() {
        let mut m = RestoreMemory::new();
        m.remember_if_absent(1, saved(1));
        m.remember_if_absent(1, saved(2));
        assert_eq!(m.get(1), Some(saved(1)));
        assert_eq!(m.get(1), Some(saved(1)));
        m.remove(1);
        assert_eq!(m.get(1), None);
        for k in 0..513u64 {
            m.remember_if_absent(k, saved(k as i32));
        }
        assert_eq!(m.len(), 512);
        assert_eq!(m.get(0), None);
        assert_eq!(m.get(512), Some(saved(512)));
    }
}
