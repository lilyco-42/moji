//! 中继配额：TURN 服务器上能同时占几个分配。
//!
//! 为什么需要一层本地账本：每个对端一份 `TurnClient`，也就每个对端一次 ALLOCATE。
//! TURN 服务器的配额是**按 IP + 用户名**算的（典型值 4~16），本地限速管不住这个——
//! 它管的是「发出多少字节」，不是「占了多少分配」。超了之后服务器返回 486
//! Allocation Quota Reached，表现就是「第 N 个对端连不上」，而前 N-1 个都好好的，
//! 用户完全看不出规律。
//!
//! 所以本地先记一笔，超了就在 `swap/offer` 明确说「配额满了」，而不是发出去等服务器拒。
//!
//! 记账对象是**对端**而不是 `TurnClient`：分配跟着对端生命周期走（对端被清掉，
//! 分配也该被 RELEASE 掉），两者一一对应。

/// 中继配额账本。
///
/// `max_allocations == 0` 表示不限（默认）：多数人是自建 coturn，配额足够；
/// 用公共 TURN 服务时再按需设成服务器的实际配额。
#[derive(Debug, Clone, Default)]
pub struct RelayQuota {
    max_allocations: u8,
    /// 已占用的对端 id。用 `Vec` 而不是 `HashSet`：对端数量以 `max_peers` 为上限
    /// （配置校验限制在 1..=64），线性查找比哈希更快也更好读。
    holders: Vec<String>,
}

impl RelayQuota {
    pub fn new(max_allocations: u8) -> Self {
        Self {
            max_allocations,
            holders: Vec::new(),
        }
    }

    /// 配额上限，0 表示不限。
    pub fn limit(&self) -> u8 {
        self.max_allocations
    }

    pub fn set_limit(&mut self, max_allocations: u8) {
        self.max_allocations = max_allocations;
    }

    pub fn used(&self) -> usize {
        self.holders.len()
    }

    /// 还能不能再占一个。
    pub fn has_room(&self) -> bool {
        self.max_allocations == 0 || self.holders.len() < usize::from(self.max_allocations)
    }

    /// 占一个。已占过的对端重复占不报错（幂等：`swap/offer` 重试时不该被自己挡住）。
    ///
    /// 返回 `false` 表示配额满了——调用方应当**在分配之前**问 `has_room`，
    /// 这里的返回值只是兜底断言。
    pub fn acquire(&mut self, peer_id: &str) -> bool {
        if self.holders.iter().any(|h| h == peer_id) {
            return true;
        }
        if !self.has_room() {
            return false;
        }
        self.holders.push(peer_id.to_string());
        true
    }

    /// 释放。对端被清理 / 主动断开时调用。
    ///
    /// 返回是否真的释放了（重复释放返回 `false`，让调用方知道账本和现实对不上）。
    pub fn release(&mut self, peer_id: &str) -> bool {
        let before = self.holders.len();
        self.holders.retain(|h| h != peer_id);
        self.holders.len() != before
    }

    /// 已占用者（诊断用）。
    pub fn holders(&self) -> &[String] {
        &self.holders
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unlimited_by_default() {
        let mut q = RelayQuota::default();
        assert_eq!(q.limit(), 0);
        for i in 0..100 {
            assert!(q.acquire(&format!("p{i}")));
        }
        assert_eq!(q.used(), 100);
    }

    #[test]
    fn caps_at_the_configured_number() {
        let mut q = RelayQuota::new(2);
        assert!(q.acquire("a"));
        assert!(q.acquire("b"));
        assert!(!q.has_room());
        assert!(!q.acquire("c"), "第三个要被挡下");
        assert_eq!(q.used(), 2);
        // 释放一个就能再进一个
        assert!(q.release("a"));
        assert!(q.has_room());
        assert!(q.acquire("c"));
        assert_eq!(q.holders(), ["b".to_string(), "c".to_string()]);
    }

    #[test]
    fn reacquiring_the_same_peer_is_idempotent() {
        // swap/offer 重试会带着同一个对端 id 再问一次，不该被自己挡住
        let mut q = RelayQuota::new(1);
        assert!(q.acquire("a"));
        assert!(q.acquire("a"));
        assert_eq!(q.used(), 1);
    }

    #[test]
    fn releasing_an_unknown_peer_reports_false() {
        let mut q = RelayQuota::new(1);
        assert!(q.acquire("a"));
        assert!(!q.release("b"), "没占过的对端，释放要返回 false");
        assert_eq!(q.used(), 1);
    }
}
