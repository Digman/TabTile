//! 设置页切换器样式卡示例里的三个应用：用户系统自带的应用，图标在运行时从系统读取，名称与窗口标题写在这里。

use tabtile_platform::Bitmap;

use tabtile_core::i18n::{self, Lang};

/// 按当前语言返回左、中、右三个示例的应用名和窗口标题；切换语言只需要这些文字。
pub fn sample_texts(lang: Lang) -> [(&'static str, &'static str); 3] {
    #[cfg(target_os = "macos")]
    let labels = [
        (i18n::FINDER, i18n::DOWNLOADS),
        (i18n::NOTES, i18n::MEETING_NOTES),
        (i18n::SAFARI, i18n::FAVORITES),
    ];
    #[cfg(windows)]
    let labels = [
        (i18n::FILE_EXPLORER, i18n::DOCUMENTS),
        (i18n::NOTEPAD, i18n::MEETING_NOTES),
        (i18n::EDGE, i18n::NEW_TAB),
    ];
    labels.map(|(name, title)| (name.text(lang), title.text(lang)))
}

/// 启动时读取图标的候选路径。Safari 使用实际路径以免图标带替身角标。
#[cfg(target_os = "macos")]
pub fn icon_paths() -> [Vec<String>; 3] {
    let safari = std::fs::canonicalize("/Applications/Safari.app").map_or_else(
        |_| "/Applications/Safari.app".to_owned(),
        |p| p.to_string_lossy().into_owned(),
    );
    [
        vec!["/System/Library/CoreServices/Finder.app".into()],
        vec!["/System/Applications/Notes.app".into()],
        vec![safari],
    ]
}

/// Windows 11 优先使用商店版记事本图标，旧系统使用系统目录中的图标。
#[cfg(windows)]
pub fn icon_paths() -> [Vec<String>; 3] {
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".to_owned());
    let pf86 =
        std::env::var("ProgramFiles(x86)").unwrap_or_else(|_| r"C:\Program Files (x86)".to_owned());
    [
        vec![format!(r"{windir}\explorer.exe")],
        vec![
            r"shell:AppsFolder\Microsoft.WindowsNotepad_8wekyb3d8bbwe!App".into(),
            format!(r"{windir}\System32\notepad.exe"),
        ],
        vec![format!(r"{pf86}\Microsoft\Edge\Application\msedge.exe")],
    ]
}

/// 按候选路径为每个应用取图标：`candidates[i]` 是第 i 个应用按优先顺序排列的路径，`load` 读一组路径并返回
/// 等长的结果。先一次读全部首选路径，读不到的位置再逐个试它的后备路径；全都读不到的位置为 None。
/// 每个应用至少要有一条候选路径（`icon_paths()` 的测试保证这一点）。
pub fn pick_icons(
    candidates: &[Vec<String>],
    load: impl Fn(&[String]) -> Vec<Option<Bitmap>>,
) -> Vec<Option<Bitmap>> {
    let first: Vec<String> = candidates.iter().map(|c| c[0].clone()).collect();
    let mut icons = load(&first);
    for (icon, paths) in icons.iter_mut().zip(candidates) {
        for path in &paths[1..] {
            if icon.is_none() {
                *icon = load(std::slice::from_ref(path)).pop().flatten();
            }
        }
    }
    icons
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 假的读取函数：路径以 `ok` 开头时读到一张 1×1 的图（像素值取路径的最后一个字节，便于区分是哪条路径读到的）。
    fn fake_load(paths: &[String]) -> Vec<Option<Bitmap>> {
        paths
            .iter()
            .map(|p| {
                p.starts_with("ok").then(|| Bitmap {
                    width: 1,
                    height: 1,
                    rgba: vec![*p.as_bytes().last().expect("非空"); 4],
                })
            })
            .collect()
    }

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn pick_icons_prefers_first_then_falls_back() {
        let candidates = vec![
            // 首选读得到：用首选，不看后备。
            strings(&["ok-a", "ok-b"]),
            // 首选读不到：退回第一个读得到的后备。
            strings(&["missing", "ok-c", "ok-d"]),
            // 全都读不到：这一项为空，其余项不受影响。
            strings(&["missing", "gone"]),
            strings(&["ok-e"]),
        ];
        let got = pick_icons(&candidates, fake_load);
        let tag = |i: usize| got[i].as_ref().map(|b| b.rgba[0]);
        assert_eq!(got.len(), 4);
        assert_eq!(
            [tag(0), tag(1), tag(2), tag(3)],
            [Some(b'a'), Some(b'c'), None, Some(b'e')]
        );
    }

    #[test]
    fn pick_icons_reads_all_first_choices_in_one_call() {
        // 首选路径一次批量读取（macOS 上只启动一次辅助进程）；只有读不到的位置才逐个再读。
        let calls = std::cell::RefCell::new(Vec::new());
        let candidates = vec![strings(&["ok-a"]), strings(&["missing", "ok-b"])];
        pick_icons(&candidates, |paths| {
            calls.borrow_mut().push(paths.to_vec());
            fake_load(paths)
        });
        assert_eq!(
            *calls.borrow(),
            vec![strings(&["ok-a", "missing"]), strings(&["ok-b"])]
        );
    }

    #[test]
    fn three_samples_with_names_and_paths() {
        let paths = icon_paths();
        assert!(
            paths
                .iter()
                .all(|paths| !paths.is_empty() && paths.iter().all(|p| !p.is_empty()))
        );
        let texts = sample_texts(Lang::Zh);
        #[cfg(target_os = "macos")]
        assert_eq!(
            texts,
            [
                ("访达", "下载"),
                ("备忘录", "会议记录"),
                ("Safari 浏览器", "个人收藏")
            ]
        );
        #[cfg(windows)]
        assert_eq!(
            texts,
            [
                ("文件资源管理器", "文档"),
                ("记事本", "会议记录"),
                ("Microsoft Edge", "新标签页")
            ]
        );
        // 记事本先取新版应用的图标，取不到时退回系统目录里的 notepad.exe。
        #[cfg(windows)]
        assert!(
            paths[1].len() == 2
                && paths[1][0].starts_with(r"shell:AppsFolder\")
                && paths[1][1].ends_with(r"\System32\notepad.exe")
        );
    }
    /// 三张样式卡使用平台惯用的英文名称与标题。
    #[test]
    fn samples_follow_language() {
        let entries = sample_texts(tabtile_core::i18n::Lang::En);
        #[cfg(windows)]
        assert_eq!(
            entries,
            [
                ("File Explorer", "Documents"),
                ("Notepad", "Meeting Notes"),
                ("Microsoft Edge", "New tab")
            ]
        );
        #[cfg(target_os = "macos")]
        assert_eq!(
            entries,
            [
                ("Finder", "Downloads"),
                ("Notes", "Meeting Notes"),
                ("Safari", "Favorites")
            ]
        );
    }
}
