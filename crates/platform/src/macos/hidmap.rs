//! `hidutil` 的 `UserKeyMapping` 属性（系统级键位映射表）与 Hyper Key 恢复记录的纯函数：解析、合并、撤销、序列化。

/// 映射表里的一条：把 HID 用法值 `src` 的键当作 `dst`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mapping {
    pub src: u64,
    pub dst: u64,
}

/// Hyper Key 写入映射前留下的恢复记录：自己的条目、被它顶掉的别的软件对同一个键的映射目标，
/// 以及写入前表里是否已有同样的条目（`kept`：那是别的软件写的，撤销时不归自己删）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Record {
    pub ours: Mapping,
    pub displaced: Option<u64>,
    pub kept: bool,
}

/// `hidutil property --get UserKeyMapping` 读到的映射表。
#[derive(Debug, PartialEq, Eq)]
pub enum Tables {
    /// 各键盘服务的表相同（不计条目顺序）：整表写入不会改动别的软件的设置。
    Shared(Vec<Mapping>),
    /// 有软件给某个键盘单独设置了映射：整表写入会把它复制到所有键盘，所以不写（用户 2026-12-20 决定）。
    PerKeyboard,
}

/// 解析 `hidutil property --get UserKeyMapping` 的输出。输出按键盘服务逐行列出各自的表（`(null)`、空表或若干
/// `{ … }` 条目，数值为十进制；读不出两个字段的条目跳过）；`(null)` 的服务（非键盘服务）不参与比较。
/// 没有服务列表时整段当作一张表。
pub fn parse(text: &str) -> Tables {
    let tables: Vec<Vec<Mapping>> = if text.contains("UserKeyMapping") {
        text.split("UserKeyMapping")
            .skip(1)
            .filter(|value| !value.trim_start().starts_with("(null)"))
            .map(entries)
            .collect()
    } else {
        vec![entries(text)]
    };
    let sorted = |t: &[Mapping]| {
        let mut t = t.to_vec();
        t.sort_by_key(|m| (m.src, m.dst));
        t
    };
    match tables.split_first() {
        None => Tables::Shared(Vec::new()),
        Some((first, rest)) if rest.iter().all(|t| sorted(t) == sorted(first)) => {
            Tables::Shared(first.clone())
        }
        Some(_) => Tables::PerKeyboard,
    }
}

/// 一张表里的条目，相同条目只保留第一次出现的。
fn entries(table: &str) -> Vec<Mapping> {
    let mut list: Vec<Mapping> = Vec::new();
    let entries = table.split('{').skip(1).filter_map(|block| {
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

/// 把 `ours` 并入现有映射表，返回新表与恢复记录。表里已有同样的条目时原样不动，记为 `kept`；
/// 否则去掉同一个键的旧条目再追加，记下被顶掉的别的映射的目标。
pub fn merged(existing: &[Mapping], ours: Mapping) -> (Vec<Mapping>, Record) {
    if existing.contains(&ours) {
        let record = Record {
            ours,
            displaced: None,
            kept: true,
        };
        return (existing.to_vec(), record);
    }
    let displaced = existing.iter().find(|m| m.src == ours.src).map(|m| m.dst);
    let mut list: Vec<Mapping> = existing
        .iter()
        .copied()
        .filter(|m| m.src != ours.src)
        .collect();
    list.push(ours);
    let record = Record {
        ours,
        displaced,
        kept: false,
    };
    (list, record)
}

/// 按恢复记录撤销：`kept` 时一概不动（那一条不是自己写的；它若已被删掉也不写回）；否则只删与 `ours`
/// 完全相同的条目，当初被顶掉的映射在该键空出来时补回。
pub fn restored(existing: &[Mapping], r: Record) -> Vec<Mapping> {
    if r.kept {
        return existing.to_vec();
    }
    let mut list: Vec<Mapping> = existing.iter().copied().filter(|m| *m != r.ours).collect();
    if let Some(dst) = r.displaced
        && !list.iter().any(|m| m.src == r.ours.src)
    {
        list.push(Mapping {
            src: r.ours.src,
            dst,
        });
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
        "{{\"src\":{},\"dst\":{},\"displaced\":{displaced},\"kept\":{}}}",
        r.ours.src, r.ours.dst, r.kept
    )
}

/// 解析恢复记录；格式不对时为 `None`。没有 `kept` 字段（早先写下的记录）时按 `false`。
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
    let kept = match field(&compact, "kept") {
        None | Some("false") => false,
        Some("true") => true,
        Some(_) => return None,
    };
    Some(Record {
        ours: Mapping {
            src: field(&compact, "src")?.parse().ok()?,
            dst: field(&compact, "dst")?.parse().ok()?,
        },
        displaced,
        kept,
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
        assert_eq!(parse("(null)"), Tables::Shared(vec![]));
        assert_eq!(parse("(\n)"), Tables::Shared(vec![]));
        let text = "(\n        {\n        HIDKeyboardModifierMappingDst = 30064771181;\n        HIDKeyboardModifierMappingSrc = 30064771129;\n    }\n)";
        assert_eq!(parse(text), Tables::Shared(vec![OURS]));
        let two = format!(
            "(\n    {{\n    HIDKeyboardModifierMappingDst = {};\n    HIDKeyboardModifierMappingSrc = {};\n}},\n    {{\n    HIDKeyboardModifierMappingSrc = {};\n    HIDKeyboardModifierMappingDst = {};\n}}\n)",
            OTHER.dst, OTHER.src, OURS.src, OURS.dst
        );
        assert_eq!(parse(&two), Tables::Shared(vec![OTHER, OURS]));
        // 实际输出（macOS 虚拟机实测）：每个键盘服务一行，同一张表重复出现，非键盘服务为 (null)，不参与比较。
        let entry = format!(
            "(\n        {{\n        HIDKeyboardModifierMappingDst = {};\n        HIDKeyboardModifierMappingSrc = {};\n    }}\n)",
            OTHER.dst, OTHER.src
        );
        let table = format!(
            "RegistryID  Key                   Value\n10000018b   UserKeyMapping   {entry}\n7cf641c6000001   UserKeyMapping   (null)\n1000001c2   UserKeyMapping   {entry}\n"
        );
        assert_eq!(parse(&table), Tables::Shared(vec![OTHER]));
    }

    /// 有软件给某个键盘单独设置了映射（本机实测：只有一个虚拟键盘服务有条目，其余为空表）时不算共用的表；
    /// 只是条目顺序不同仍算相同。
    #[test]
    fn per_keyboard_tables_are_detected() {
        let table = |items: &[Mapping]| {
            let entries: Vec<String> = items
                .iter()
                .map(|m| {
                    format!(
                        "    {{\n    HIDKeyboardModifierMappingDst = {};\n    HIDKeyboardModifierMappingSrc = {};\n}}",
                        m.dst, m.src
                    )
                })
                .collect();
            format!("(\n{}\n)", entries.join(",\n"))
        };
        let one = table(&[OTHER]);
        let host = format!(
            "RegistryID  Key                   Value\n10000075d   UserKeyMapping   (\n)\n100021866   UserKeyMapping   {one}\n100000a8b   UserKeyMapping   (\n)\n"
        );
        assert_eq!(parse(&host), Tables::PerKeyboard);
        let (ab, ba) = (table(&[OTHER, OURS]), table(&[OURS, OTHER]));
        let reordered = format!(
            "RegistryID  Key                   Value\n1000001   UserKeyMapping   {ab}\n1000002   UserKeyMapping   {ba}\n7cf641c6000001   UserKeyMapping   (null)\n"
        );
        assert_eq!(parse(&reordered), Tables::Shared(vec![OTHER, OURS]));
    }

    /// 自己写入的条目的恢复记录。
    fn ours_record(displaced: Option<u64>) -> Record {
        Record {
            ours: OURS,
            displaced,
            kept: false,
        }
    }

    /// 合并时保留别的键的映射；同一个键原有别的映射时顶掉并记下它的目标。
    #[test]
    fn merge_keeps_others_and_reports_displaced() {
        assert_eq!(
            merged(&[OTHER, ESC], OURS),
            (vec![OTHER, OURS], ours_record(Some(0x700000029)))
        );
        assert_eq!(
            merged(&[OTHER], OURS),
            (vec![OTHER, OURS], ours_record(None))
        );
    }

    /// 写入前表里已有同样的条目（别的软件也把这个键映射成同一个中转键）：撤销时留着它；它若在此期间被别的软件删掉，也不写回。
    #[test]
    fn identical_entry_from_another_app_survives() {
        let (list, record) = merged(&[OTHER, OURS], OURS);
        assert_eq!(list, [OTHER, OURS]);
        assert!(record.kept);
        assert_eq!(restored(&list, record), list);
        assert_eq!(restored(&[OTHER], record), [OTHER]);
    }

    /// 撤销只删自己的条目；之前被顶掉的别的映射在该键空出来时补回。
    #[test]
    fn stale_record_removes_only_ours() {
        assert_eq!(restored(&[OTHER, OURS], ours_record(None)), [OTHER]);
        assert_eq!(restored(&[OTHER], ours_record(None)), [OTHER]);
        assert_eq!(
            restored(&[OTHER, OURS], ours_record(Some(0x700000029))),
            [OTHER, ESC]
        );
        // 该键已被别的软件重新映射：不覆盖，也不补回。
        let tab = Mapping {
            src: 0x700000039,
            dst: 0x70000002B,
        };
        assert_eq!(restored(&[tab], ours_record(Some(0x700000029))), [tab]);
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

    /// 恢复记录读写一致；早先没有 `kept` 字段的记录按 `false` 读；格式不对的文本读不出。
    #[test]
    fn record_round_trip() {
        let kept = Record {
            kept: true,
            ..ours_record(None)
        };
        for r in [ours_record(None), ours_record(Some(0x700000029)), kept] {
            assert_eq!(parse_record(&record_json(r)), Some(r));
        }
        assert_eq!(
            record_json(ours_record(None)),
            r#"{"src":30064771129,"dst":30064771181,"displaced":null,"kept":false}"#
        );
        assert_eq!(
            parse_record(r#"{"src":30064771129,"dst":30064771181,"displaced":null}"#),
            Some(ours_record(None))
        );
        assert_eq!(parse_record("{}"), None);
        assert_eq!(
            parse_record(r#"{"src":1,"dst":"x","displaced":null}"#),
            None
        );
    }
}
