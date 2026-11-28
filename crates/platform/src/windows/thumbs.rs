//! Windows 缩略图：把可见项的 DWM 实时缩略图注册到浮层窗口上。
//! DWM 调用经 `DwmApi` 抽象，单元测试用假实现。实测分层浮层上的 DWM 缩略图可见，其他虚拟桌面的窗口也可见。

use std::collections::HashMap;

use windows::Win32::Foundation::{HWND, RECT};

/// DWM 调用的抽象：真实实现转调 DwmRegisterThumbnail / DwmUpdateThumbnailProperties / DwmUnregisterThumbnail。
pub(crate) trait DwmApi {
    /// 在 `dest` 上注册 `src` 的缩略图，返回句柄；失败为 None。
    fn register(&mut self, dest: HWND, src: HWND) -> Option<isize>;
    /// 设置目标矩形（`dest` 客户区物理像素）与可见属性；失败为 false。
    fn update(&mut self, thumb: isize, rect: RECT, visible: bool) -> bool;
    /// 注销。
    fn unregister(&mut self, thumb: isize);
}

/// 浮层上已注册的缩略图：源窗口句柄 → 缩略图句柄；同一列表里一个窗口只出现一次。
pub(crate) struct DwmThumbs<D: DwmApi> {
    api: D,
    map: HashMap<isize, isize>,
}

impl<D: DwmApi> DwmThumbs<D> {
    /// 以 DWM 调用实现创建，表为空。
    pub fn new(api: D) -> Self {
        DwmThumbs {
            api,
            map: HashMap::new(),
        }
    }

    /// 按本次可见的 (项下标, 源窗口, 目标矩形像素) 同步：新的注册，已有的更新位置与可见属性，其余注销。
    /// 注册失败、或更新失败（含已有句柄）的项注销并移出表，结果为 false，调用方画大号图标。
    pub fn sync(&mut self, dest: HWND, want: &[(usize, HWND, RECT)]) -> Vec<(usize, bool)> {
        let keep: Vec<isize> = want.iter().map(|(_, src, _)| src.0 as isize).collect();
        let gone: Vec<isize> = self
            .map
            .keys()
            .copied()
            .filter(|src| !keep.contains(src))
            .collect();
        for src in gone {
            if let Some(thumb) = self.map.remove(&src) {
                self.api.unregister(thumb);
            }
        }
        want.iter()
            .map(|&(i, src, rect)| {
                let key = src.0 as isize;
                let thumb = match self.map.get(&key) {
                    Some(t) => *t,
                    None => match self.api.register(dest, src) {
                        Some(t) => {
                            self.map.insert(key, t);
                            t
                        }
                        None => return (i, false),
                    },
                };
                if self.api.update(thumb, rect, true) {
                    (i, true)
                } else {
                    self.api.unregister(thumb);
                    self.map.remove(&key);
                    (i, false)
                }
            })
            .collect()
    }

    /// 注销全部（浮层隐藏时）。
    pub fn clear(&mut self) {
        for (_, thumb) in self.map.drain() {
            self.api.unregister(thumb);
        }
    }

    /// 当前已注册的缩略图数。
    pub fn registered(&self) -> usize {
        self.map.len()
    }
}

/// 真实的 DWM 调用。
pub(crate) struct Dwm;

impl DwmApi for Dwm {
    fn register(&mut self, dest: HWND, src: HWND) -> Option<isize> {
        // SAFETY: 两个参数为窗口句柄；源窗口已销毁时调用失败。
        unsafe { windows::Win32::Graphics::Dwm::DwmRegisterThumbnail(dest, src) }.ok()
    }

    fn update(&mut self, thumb: isize, rect: RECT, visible: bool) -> bool {
        use windows::Win32::Graphics::Dwm::{
            DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_VISIBLE,
            DwmUpdateThumbnailProperties,
        };
        let props = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY,
            rcDestination: rect,
            opacity: 255,
            fVisible: visible.into(),
            ..Default::default()
        };
        // SAFETY: 句柄由 DwmRegisterThumbnail 返回；源窗口已销毁时调用失败。
        unsafe { DwmUpdateThumbnailProperties(thumb, &props) }.is_ok()
    }

    fn unregister(&mut self, thumb: isize) {
        // SAFETY: 句柄由 DwmRegisterThumbnail 返回，只注销一次。
        let _ = unsafe { windows::Win32::Graphics::Dwm::DwmUnregisterThumbnail(thumb) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    /// 假 DWM：句柄从 1 递增；`fail_register`、`fail_update` 里的源窗口或句柄调用失败；记录注销过的句柄。
    #[derive(Default)]
    struct Fake {
        next: isize,
        fail_register: HashSet<isize>,
        fail_update: HashSet<isize>,
        unregistered: Vec<isize>,
    }

    impl DwmApi for Fake {
        fn register(&mut self, _dest: HWND, src: HWND) -> Option<isize> {
            if self.fail_register.contains(&(src.0 as isize)) {
                return None;
            }
            self.next += 1;
            Some(self.next)
        }

        fn update(&mut self, thumb: isize, _rect: RECT, _visible: bool) -> bool {
            !self.fail_update.contains(&thumb)
        }

        fn unregister(&mut self, thumb: isize) {
            self.unregistered.push(thumb);
        }
    }

    fn h(n: isize) -> HWND {
        HWND(n as *mut _)
    }

    const DEST: HWND = HWND(100 as *mut _);
    const R: RECT = RECT {
        left: 0,
        top: 0,
        right: 10,
        bottom: 10,
    };

    #[test]
    fn update_failure_unregisters() {
        let mut t = DwmThumbs::new(Fake::default());
        assert_eq!(
            t.sync(DEST, &[(0, h(1), R), (1, h(2), R)]),
            vec![(0, true), (1, true)]
        );
        assert_eq!(t.registered(), 2);
        // 窗口 1 的句柄为 1：下一次更新失败。
        t.api.fail_update.insert(1);
        assert_eq!(
            t.sync(DEST, &[(0, h(1), R), (1, h(2), R)]),
            vec![(0, false), (1, true)]
        );
        assert_eq!(t.api.unregistered, vec![1]);
        assert_eq!(t.registered(), 1);
    }

    #[test]
    fn register_failure_reports_false() {
        let mut t = DwmThumbs::new(Fake::default());
        t.api.fail_register.insert(3);
        assert_eq!(
            t.sync(DEST, &[(0, h(3), R), (1, h(4), R)]),
            vec![(0, false), (1, true)]
        );
        assert_eq!(t.registered(), 1);
        assert!(t.api.unregistered.is_empty());
    }

    #[test]
    fn scroll_out_unregisters() {
        let mut t = DwmThumbs::new(Fake::default());
        t.sync(DEST, &[(0, h(1), R), (1, h(2), R)]);
        // 窗口 1 滚出可视区，窗口 3 滚入。
        assert_eq!(
            t.sync(DEST, &[(1, h(2), R), (2, h(3), R)]),
            vec![(1, true), (2, true)]
        );
        assert_eq!(t.api.unregistered, vec![1]);
        assert_eq!(t.registered(), 2);
        t.clear();
        assert_eq!((t.registered(), t.api.unregistered.len()), (0, 3));
    }
}
