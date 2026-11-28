//! 接管系统 ⌘Tab 时的系统符号热键所有权记录：关闭系统热键的进程异常退出后，下次启动据此恢复。
//!
//! 系统符号热键 1 对应 ⌘Tab（正向），2 对应 ⌘⇧Tab（反向）。本程序只恢复自己关闭过的位：
//! 关闭前先把“将由本程序关闭”的位写入 `cmdtab.json`（与已有记录合并、不覆盖），注册失败的方向立即恢复，
//! 整套停用时恢复全部记录的位并删除文件。本模块只做决定，读写文件和系统位由调用方完成。

/// 本程序关闭了哪些位（true = 本程序关闭了它，退出时要恢复）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CmdTabRecord {
    pub bits: [bool; 2],
}

/// 注册前：`wanted` 为要接管的方向。返回要写入的记录（已记为 true 的保持，本次要从启用改为关闭的置 true）和要关闭的位。
pub fn plan_disable(
    existing: Option<CmdTabRecord>,
    enabled_now: [bool; 2],
    wanted: [bool; 2],
) -> (CmdTabRecord, [bool; 2]) {
    let old = existing.unwrap_or_default().bits;
    let off = [0, 1].map(|d| wanted[d] && enabled_now[d]);
    (
        CmdTabRecord {
            bits: [0, 1].map(|d| old[d] || off[d]),
        },
        off,
    )
}

/// 注册后对账：`registered` 为各方向是否接管成功（未注册的方向为 false）。
/// 返回新记录（record ∧ registered）与要立即恢复的位（record ∧ ¬registered）。
pub fn plan_rollback(record: CmdTabRecord, registered: [bool; 2]) -> (CmdTabRecord, [bool; 2]) {
    let keep = [0, 1].map(|d| record.bits[d] && registered[d]);
    (
        CmdTabRecord { bits: keep },
        [0, 1].map(|d| record.bits[d] && !registered[d]),
    )
}

/// 整套停用时：返回要重新启用的位（记录里为 true 的位）。
pub fn plan_restore(existing: Option<CmdTabRecord>) -> [bool; 2] {
    existing.unwrap_or_default().bits
}

/// 记录的 JSON 形式：`{"1":true,"2":false}`。
pub fn to_json(r: CmdTabRecord) -> String {
    format!("{{\"1\":{},\"2\":{}}}", r.bits[0], r.bits[1])
}

/// 解析记录；格式不对时为 None。
pub fn from_json(text: &str) -> Option<CmdTabRecord> {
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let bit = |key: &str| {
        if compact.contains(&format!("\"{key}\":true")) {
            Some(true)
        } else if compact.contains(&format!("\"{key}\":false")) {
            Some(false)
        } else {
            None
        }
    };
    Some(CmdTabRecord {
        bits: [bit("1")?, bit("2")?],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(a: bool, b: bool) -> CmdTabRecord {
        CmdTabRecord { bits: [a, b] }
    }

    #[test]
    fn disable_records_only_bits_we_turn_off() {
        let (r, off) = plan_disable(None, [true, false], [true, true]);
        assert_eq!((r, off), (rec(true, false), [true, false]));
        // 不接管的方向不动。
        let (r, off) = plan_disable(None, [true, true], [true, false]);
        assert_eq!((r, off), (rec(true, false), [true, false]));
    }

    #[test]
    fn existing_record_is_merged_not_overwritten() {
        let (r, off) = plan_disable(Some(rec(true, true)), [false, false], [true, true]);
        assert_eq!((r, off), (rec(true, true), [false, false]));
    }

    #[test]
    fn reverse_registration_failure_restores_bit_2() {
        let (r, _) = plan_disable(None, [true, true], [true, true]);
        assert_eq!(r, rec(true, true));
        assert_eq!(
            plan_rollback(r, [true, false]),
            (rec(true, false), [false, true])
        );
    }

    #[test]
    fn crash_restart_partial_failure_restores_owned_bit() {
        let (r, off) = plan_disable(Some(rec(true, true)), [false, false], [true, true]);
        assert_eq!((r, off), (rec(true, true), [false, false]));
        assert_eq!(
            plan_rollback(r, [true, false]),
            (rec(true, false), [false, true])
        );
    }

    #[test]
    fn forward_failure_restores_bit_1() {
        let (r, _) = plan_disable(None, [true, true], [true, true]);
        assert_eq!(
            plan_rollback(r, [false, true]),
            (rec(false, true), [true, false])
        );
    }

    #[test]
    fn unwanted_direction_with_old_record_is_restored() {
        let (r, off) = plan_disable(Some(rec(true, true)), [false, false], [true, false]);
        assert_eq!(off, [false, false]);
        assert_eq!(
            plan_rollback(r, [true, false]),
            (rec(true, false), [false, true])
        );
    }

    #[test]
    fn restore_only_recorded_bits() {
        assert_eq!(plan_restore(Some(rec(true, false))), [true, false]);
        assert_eq!(plan_restore(None), [false, false]);
    }

    #[test]
    fn json_roundtrip() {
        assert_eq!(
            from_json(&to_json(rec(true, false))),
            Some(rec(true, false))
        );
        assert_eq!(
            from_json("{ \"1\": false, \"2\": true }"),
            Some(rec(false, true))
        );
        assert_eq!(from_json("garbage"), None);
    }
}
