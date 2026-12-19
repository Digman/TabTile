//! `hidutil` 的 `UserKeyMapping` 属性（系统级键位映射表）与 Hyper Key 恢复记录的纯函数：解析、合并、撤销、序列化。

/// 映射表里的一条：把 HID 用法值 `src` 的键当作 `dst`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mapping {
    pub src: u64,
    pub dst: u64,
}

/// Hyper Key 写入映射前留下的恢复记录：自己的条目，以及被它顶掉的别的软件对同一个键的映射目标。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Record {
    pub ours: Mapping,
    pub displaced: Option<u64>,
}

/// 解析 `hidutil property --get UserKeyMapping` 的输出（`(null)`、空表或若干 `{ … }` 条目，数值为十进制）；
/// 读不出两个字段的条目跳过。输出按键盘服务逐行列出同一张表，相同条目只保留第一次出现的。
pub fn parse(text: &str) -> Vec<Mapping> {
    let mut list: Vec<Mapping> = Vec::new();
    let entries = text.split('{').skip(1).filter_map(|block| {
        let block = block.split('}').next()?;
        let field = |name: &str| -> Option<u64> {
            let rest = &block[block.find(name)? + name.len()..];
            rest.trim_start()
                .strip_prefix('=')?
                .split(';')
                .next()?
                .trim()
                .parse()
                .ok()
        };
        Some(Mapping {
            src: field("HIDKeyboardModifierMappingSrc")?,
            dst: field("HIDKeyboardModifierMappingDst")?,
        })
    });
    for m in entries {
        if !list.contains(&m) {
            list.push(m);
        }
    }
    list
}

/// 把 `ours` 并入现有映射表：去掉同一个键的旧条目再追加。第二项为被顶掉的别的映射的目标（原有的正是 `ours` 时为 `None`）。
pub fn merged(existing: &[Mapping], ours: Mapping) -> (Vec<Mapping>, Option<u64>) {
    let displaced = existing
        .iter()
        .find(|m| m.src == ours.src && **m != ours)
        .map(|m| m.dst);
    let mut list: Vec<Mapping> = existing
        .iter()
        .copied()
        .filter(|m| m.src != ours.src)
        .collect();
    list.push(ours);
    (list, displaced)
}

/// 从现有映射表撤掉 `ours`（只删完全相同的条目）；`displaced` 为当初被顶掉的映射目标，该键空出来时补回。
pub fn restored(existing: &[Mapping], ours: Mapping, displaced: Option<u64>) -> Vec<Mapping> {
    let mut list: Vec<Mapping> = existing.iter().copied().filter(|m| *m != ours).collect();
    if let Some(dst) = displaced
        && !list.iter().any(|m| m.src == ours.src)
    {
        list.push(Mapping { src: ours.src, dst });
    }
    list
}

/// `hidutil property --set` 的参数。
pub fn set_arg(list: &[Mapping]) -> String {
    let items: Vec<String> = list
        .iter()
        .map(|m| {
            format!(
                "{{\"HIDKeyboardModifierMappingSrc\":{},\"HIDKeyboardModifierMappingDst\":{}}}",
                m.src, m.dst
            )
        })
        .collect();
    format!("{{\"UserKeyMapping\":[{}]}}", items.join(","))
}

/// 恢复记录的文件内容。
pub fn record_json(r: Record) -> String {
    let displaced = r.displaced.map_or("null".to_owned(), |d| d.to_string());
    format!(
        "{{\"src\":{},\"dst\":{},\"displaced\":{displaced}}}",
        r.ours.src, r.ours.dst
    )
}

/// 解析恢复记录；格式不对时为 `None`。
pub fn parse_record(text: &str) -> Option<Record> {
    fn field<'a>(compact: &'a str, key: &str) -> Option<&'a str> {
        let tag = format!("\"{key}\":");
        let rest = &compact[compact.find(&tag)? + tag.len()..];
        rest.split([',', '}']).next()
    }
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let displaced = match field(&compact, "displaced")? {
        "null" => None,
        n => Some(n.parse().ok()?),
    };
    Some(Record {
        ours: Mapping {
            src: field(&compact, "src")?.parse().ok()?,
            dst: field(&compact, "dst")?.parse().ok()?,
        },
        displaced,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const OURS: Mapping = Mapping {
        src: 0x700000039,
        dst: 0x70000006D,
    };
    const OTHER: Mapping = Mapping {
        src: 0x7000000E6,
        dst: 0x7000000E7,
    };
    /// 别的软件把大写锁定映射成 Esc。
    const ESC: Mapping = Mapping {
        src: 0x700000039,
        dst: 0x700000029,
    };

    /// `hidutil property --get UserKeyMapping` 的三种输出：未设置、空表、有条目（数值为十进制）。
    #[test]
    fn parse_hidutil_output() {
        assert_eq!(parse("(null)"), []);
        assert_eq!(parse("(\n)"), []);
        let text = "(\n        {\n        HIDKeyboardModifierMappingDst = 30064771181;\n        HIDKeyboardModifierMappingSrc = 30064771129;\n    }\n)";
        assert_eq!(parse(text), [OURS]);
        let two = format!(
            "(\n    {{\n    HIDKeyboardModifierMappingDst = {};\n    HIDKeyboardModifierMappingSrc = {};\n}},\n    {{\n    HIDKeyboardModifierMappingSrc = {};\n    HIDKeyboardModifierMappingDst = {};\n}}\n)",
            OTHER.dst, OTHER.src, OURS.src, OURS.dst
        );
        assert_eq!(parse(&two), [OTHER, OURS]);
        // 实际输出（macOS 虚拟机实测）：每个键盘服务一行，同一张表重复出现，非键盘服务为 (null)。
        let entry = format!(
            "(\n        {{\n        HIDKeyboardModifierMappingDst = {};\n        HIDKeyboardModifierMappingSrc = {};\n    }}\n)",
            OTHER.dst, OTHER.src
        );
        let table = format!(
            "RegistryID  Key                   Value\n10000018b   UserKeyMapping   {entry}\n7cf641c6000001   UserKeyMapping   (null)\n1000001c2   UserKeyMapping   {entry}\n"
        );
        assert_eq!(parse(&table), [OTHER]);
    }

    /// 合并时保留别的键的映射；同一个键原有别的映射时顶掉并报告它的目标，原有的正是自己的映射时不算顶掉。
    #[test]
    fn merge_keeps_others_and_reports_displaced() {
        assert_eq!(
            merged(&[OTHER, ESC], OURS),
            (vec![OTHER, OURS], Some(0x700000029))
        );
        assert_eq!(merged(&[OTHER], OURS), (vec![OTHER, OURS], None));
        assert_eq!(merged(&[OURS, OTHER], OURS), (vec![OTHER, OURS], None));
    }

    /// 撤销只删自己的条目；之前被顶掉的别的映射在该键空出来时补回。
    #[test]
    fn stale_record_removes_only_ours() {
        assert_eq!(restored(&[OTHER, OURS], OURS, None), [OTHER]);
        assert_eq!(restored(&[OTHER], OURS, None), [OTHER]);
        assert_eq!(
            restored(&[OTHER, OURS], OURS, Some(0x700000029)),
            [OTHER, ESC]
        );
        // 该键已被别的软件重新映射：不覆盖，也不补回。
        let tab = Mapping {
            src: 0x700000039,
            dst: 0x70000002B,
        };
        assert_eq!(restored(&[tab], OURS, Some(0x700000029)), [tab]);
    }

    /// `hidutil property --set` 的参数：JSON，数值为十进制。
    #[test]
    fn set_arg_is_hidutil_json() {
        assert_eq!(
            set_arg(&[OURS]),
            r#"{"UserKeyMapping":[{"HIDKeyboardModifierMappingSrc":30064771129,"HIDKeyboardModifierMappingDst":30064771181}]}"#
        );
        assert_eq!(set_arg(&[]), r#"{"UserKeyMapping":[]}"#);
    }

    /// 恢复记录读写一致；格式不对的文本读不出。
    #[test]
    fn record_round_trip() {
        for r in [
            Record {
                ours: OURS,
                displaced: None,
            },
            Record {
                ours: OURS,
                displaced: Some(0x700000029),
            },
        ] {
            assert_eq!(parse_record(&record_json(r)), Some(r));
        }
        assert_eq!(
            record_json(Record {
                ours: OURS,
                displaced: None
            }),
            r#"{"src":30064771129,"dst":30064771181,"displaced":null}"#
        );
        assert_eq!(parse_record("{}"), None);
        assert_eq!(
            parse_record(r#"{"src":1,"dst":"x","displaced":null}"#),
            None
        );
    }
}
