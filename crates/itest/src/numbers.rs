//! `numbers` 子命令：屏幕编号角标的端到端用例。
//!
//! 宿主 A 放在第 1 块屏可用区域的左上角（被第 1 块的角标盖住一部分），宿主 B 放在它右下方并切到前台。
//! 显示角标后核对：每块屏左上角各有一个位置与大小正确的角标；前台仍是 B（不抢焦点）；点第 1 块角标的中心，
//! A 切到前台（鼠标穿透到下面的窗口）；隐藏后不再有可见的角标。

use std::time::Duration;

use tabtile_platform::{Display, Rect};

use crate::hover::wait_front;
#[cfg(target_os = "macos")]
use crate::mac as sys;
use crate::switcher::plat;
#[cfg(windows)]
use crate::win as sys;
use crate::{Cases, harness, out};

const TITLE_A: &str = "DN-A";
const TITLE_B: &str = "DN-B";

/// 期望的角标位置：可用区域左上角内缩 24、边长 96（macOS 为点；Windows 为物理像素，乘该屏倍率）。
fn expected(d: &Display) -> Rect {
    let s = if cfg!(windows) { d.scale } else { 1.0 };
    let px = |v: f64| (v * s).round() as i32;
    Rect {
        x: d.work.x + px(24.0),
        y: d.work.y + px(24.0),
        w: px(96.0),
        h: px(96.0),
    }
}

/// 运行全部用例。
pub fn numbers_e2e() -> bool {
    harness::run(|| {
        let mut c = Cases::new();
        harness::on_main(|_| sys::close_hosts());
        plat::kill_all();
        let ds = harness::on_main(|_| tabtile_platform::displays());
        let Some(work) = ds.first().map(|d| d.work) else {
            c.check("numbers_displays", false, "没有显示器");
            return false;
        };
        let fa = Rect {
            x: work.x,
            y: work.y,
            w: 500,
            h: 400,
        };
        let fb = Rect {
            x: work.x + 600,
            y: work.y + 150,
            ..fa
        };
        let (Some(a), Some(b)) = (plat::launch(TITLE_A, &[]), plat::launch(TITLE_B, &[])) else {
            c.check("numbers_hosts", false, "打不开两个宿主");
            plat::kill_all();
            return false;
        };
        for (title, frame) in [(TITLE_A, fa), (TITLE_B, fb)] {
            let placed = harness::on_main(move |_| {
                tabtile_platform::find_window(title)
                    .and_then(|w| tabtile_platform::set_frame(&w, frame).ok())
            });
            if placed.is_none() {
                out!("diag: 放不好宿主 {title}");
            }
        }
        let fronted = plat::make_front(b) && wait_front(b.pid, Duration::from_secs(2));
        c.check(
            "numbers_hosts",
            fronted,
            format!("front={:?}", plat::front_pid()),
        );
        let shown = ds.clone();
        harness::on_main(move |ctl| ctl.show_display_numbers(&shown));
        std::thread::sleep(Duration::from_millis(500));
        let frames = harness::on_main(|_| tabtile_platform::display_number_frames());
        let want: Vec<Rect> = ds.iter().map(expected).collect();
        c.check(
            "numbers_shown",
            frames.len() == want.len()
                && frames.iter().zip(&want).all(|(f, w)| sys::rect_ok(*w, *f)),
            format!("frames={frames:?} want={want:?}"),
        );
        c.check(
            "numbers_no_focus_steal",
            plat::front_pid() == Some(b.pid),
            format!("front={:?} b={}", plat::front_pid(), b.pid),
        );
        let (x, y) = want[0].center();
        plat::click_at(x, y);
        c.check(
            "numbers_click_through",
            wait_front(a.pid, Duration::from_secs(2)),
            format!("front={:?} a={}", plat::front_pid(), a.pid),
        );
        harness::on_main(|ctl| ctl.hide_display_numbers());
        std::thread::sleep(Duration::from_millis(300));
        let left = harness::on_main(|_| tabtile_platform::display_number_frames());
        c.check(
            "numbers_hidden",
            left.is_empty(),
            format!("frames={left:?}"),
        );
        plat::kill_all();
        out!("numbers: {}", if c.passed() { "ok" } else { "fail" });
        c.passed()
    })
}
