//! 换页限速：别把上行占死。
//!
//! WebRTC 的拥塞控制管的是「网能不能承受」，不管「用户愿不愿意」。一台挂着换页的机器
//! 可能同时在开会、在传文件，把上行跑满的后果不是慢一点，而是别人的语音卡成机器人。
//! 所以这里做一层**发送预算**：单位时间最多放行多少字节。
//!
//! 刻意做成「按秒窗口 + 借还」而不是令牌桶：
//!
//! - 令牌桶要调桶容量与填充速率两个参数，用户只想要一个「多少 Mbps」；
//! - 页是整块发的（`send_page` 一次几百 KB 到几 MB），细粒度限速没有意义，
//!   有意义的是「这一页能不能现在发」和「发完要等多久」。
//!
//! 所以策略是：**整页准入**。额度不够就整页推迟，不做切片发送——切片会让一页的
//! 发送时间拖到几十秒，用户看到的只是「卡住」，还不如明确告诉他「在排队」。

use std::time::{Duration, Instant};

/// 一秒的窗口。用固定窗口而不是滑动窗口：换页是低频事件，固定窗口的边界突刺
/// （跨窗口时可能瞬间发出两倍额度）对「别占满上行」这个目标无害。
const WINDOW: Duration = Duration::from_secs(1);

/// 发送预算。
///
/// `bytes_per_sec == 0` 表示不限速（默认）：多数场景是同一局域网两台自己的设备，
/// 限速只会让人等。
#[derive(Debug, Clone)]
pub struct RateLimiter {
    bytes_per_sec: u64,
    window_start: Instant,
    used: u64,
}

impl RateLimiter {
    /// 新建。0 或极大值都当「不限速」。
    pub fn new(bytes_per_sec: u64) -> Self {
        Self {
            bytes_per_sec,
            window_start: Instant::now(),
            used: 0,
        }
    }

    /// 当前额度（字节/秒），0 表示不限速。
    pub fn limit(&self) -> u64 {
        self.bytes_per_sec
    }

    /// 不限速？
    pub fn unlimited(&self) -> bool {
        self.bytes_per_sec == 0
    }

    /// 换一个额度。改额度时重置窗口：否则从「不限速」切到「1 MB/s」会因为
    /// 上一秒已经用掉很多而立刻被卡住，用户会觉得「刚设完就卡了」。
    pub fn set_limit(&mut self, bytes_per_sec: u64) {
        self.bytes_per_sec = bytes_per_sec;
        self.window_start = Instant::now();
        self.used = 0;
    }

    /// 这一页现在能不能发。
    ///
    /// 返回 `Ok(())` 表示放行（并已记账），`Err(等多久)` 表示额度不够、请等这么久再试。
    /// 单页大于整秒额度时**照发**（返回 Ok）：否则一个 2 MB 的页配上 1 MB/s 的额度
    /// 会永远发不出去——限速的目的是「摊平」，不是「封死」。
    pub fn try_take(&mut self, bytes: u64, now: Instant) -> Result<(), Duration> {
        if self.unlimited() {
            return Ok(());
        }
        let elapsed = now.saturating_duration_since(self.window_start);
        if elapsed >= WINDOW {
            self.window_start = now;
            self.used = 0;
        }
        if self.used + bytes <= self.bytes_per_sec || bytes > self.bytes_per_sec {
            self.used = self.used.saturating_add(bytes);
            return Ok(());
        }
        // 窗口内剩余额度：等到下一个窗口开始就能全量放行。
        let wait = WINDOW.saturating_sub(now.saturating_duration_since(self.window_start));
        Err(wait)
    }

    /// 本窗口已用字节（诊断用，进 swap state）。
    pub fn used(&self) -> u64 {
        self.used
    }
}

impl Default for RateLimiter {
    fn default() -> Self {
        // 默认不限速：同局域网两台自己的设备，限速只会让人等
        Self::new(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unlimited_always_passes() {
        let mut rl = RateLimiter::default();
        let now = Instant::now();
        for _ in 0..100 {
            assert!(rl.try_take(50 * 1024 * 1024, now).is_ok());
        }
        assert!(rl.unlimited());
    }

    #[test]
    fn over_budget_waits_for_next_window_then_passes() {
        let mut rl = RateLimiter::new(1000);
        let t0 = Instant::now();
        assert!(rl.try_take(800, t0).is_ok(), "额度内要放行");
        // 再要 400 就超了：不能发，要等到下一个窗口
        let wait = rl.try_take(400, t0).expect_err("超额应被挡下");
        assert!(wait <= WINDOW, "等待时间不该超过一个窗口：{wait:?}");
        // 窗口翻过去之后就能发
        let t1 = t0 + WINDOW + Duration::from_millis(1);
        assert!(rl.try_take(400, t1).is_ok());
    }

    #[test]
    fn page_larger_than_whole_budget_still_goes_out() {
        // 2 MB 的页 + 1 MB/s 的额度：不许它发就等于封死换页
        let mut rl = RateLimiter::new(1024 * 1024);
        let t0 = Instant::now();
        assert!(rl.try_take(2 * 1024 * 1024, t0).is_ok());
        // 但这一窗口就吃满了，下一页要等
        assert!(rl.try_take(1024, t0).is_err());
    }

    #[test]
    fn changing_limit_resets_the_window() {
        let mut rl = RateLimiter::new(0);
        let t0 = Instant::now();
        assert!(rl.try_take(10_000_000, t0).is_ok(), "不限速时随便发");
        // 切成 1 MB/s：上一秒用掉的 10 MB 不该立刻把人卡住
        rl.set_limit(1024 * 1024);
        assert_eq!(rl.used(), 0);
        assert!(rl.try_take(512 * 1024, t0).is_ok());
    }
}
