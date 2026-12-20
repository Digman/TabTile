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
    /// 各键盘的表相同：整表写入不会改动别的软件的设置。
    Shared {
        /// 各服务已有条目的并集，合并写入时的底表。
        base: Vec<Mapping>,
        /// 自己的条目是否在生效：有键盘持表时看每个持表的键盘，键盘都没持表（全局写入只落在内核服务上）时看并集。
        applied: bool,
    },
    /// 有软件给某个键盘单独设置了映射：整表写入会把它复制到所有键盘，所以不写（用户 2026-12-20 决定）。
    PerKeyboard,
}

/// 解析 `hidutil property --get UserKeyMapping` 的两份输出：`all` 为全部服务，`keyboards` 为键盘服务
/// （按用途页 1、用途 6 筛选）。输出按服务逐行列出各自的表（`(null)`、空表或若干 `{ … }` 条目，数值为十进制；
/// 读不出两个字段的条目跳过），没有服务列表时整段当作一张表。
///
/// 合并的底表取全部服务已有条目的并集：虚拟机实测全局写入落在内核服务上，键盘服务一直是 `(null)`。
/// 是否按键盘单独设置只看键盘服务：`(null)` 按空表比较（从没写过的键盘），去掉 TabTile 自己的 `ours`
/// （后接入的键盘可能没有它）后不计顺序地比较。是否生效：有键盘持表（不是 `(null)`）时要每个持表的键盘都有
/// `ours`（别的软件之后只改写键盘服务时，内核服务上残留的条目不算），键盘都没持表时看并集。
pub fn parse(all: &str, keyboards: &str, ours: Mapping) -> Tables {
    let mut union: Vec<Mapping> = Vec::new();
    for m in services(all).into_iter().flatten().flatten() {
        if !union.contains(&m) {
            union.push(m);
        }
    }
    let others = |table: Option<Vec<Mapping>>| {
        let mut t: Vec<Mapping> = table
            .unwrap_or_default()
            .into_iter()
            .filter(|m| *m != ours)
            .collect();
        t.sort_by_key(|m| (m.src, m.dst));
        t
    };
    let keyboards = services(keyboards);
    let mut held = keyboards.iter().flatten().peekable();
    let applied = if held.peek().is_some() {
        held.all(|t| t.contains(&ours))
    } else {
        union.contains(&ours)
    };
    let mut tables = keyboards.into_iter().map(others);
    let first = tables.next().unwrap_or_default();
    if tables.all(|t| t == first) {
        Tables::Shared {
            base: union,
            applied,
        }
    } else {
        Tables::PerKeyboard
    }
}

/// 各服务的表，`(null)` 为 `None`；没有服务列表时整段当作一个服务。
fn services(text: &str) -> Vec<Option<Vec<Mapping>>> {
    let table = |value: &str| (!value.trim_start().starts_with("(null)")).then(|| entries(value));
    if text.contains("UserKeyMapping") {
        text.split("UserKeyMapping").skip(1).map(table).collect()
    } else {
        vec![table(text)]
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

    /// 按服务拼出 `hidutil property --get UserKeyMapping` 的输出：`None` 为 `(null)`，空切片为空表。
    fn out(services: &[(&str, Option<&[Mapping]>)]) -> String {
        let mut text = String::from("RegistryID  Key                   Value\n");
        for (id, table) in services {
            let value = match table {
                None => "(null)".to_owned(),
                Some(items) => {
                    let entries: Vec<String> = items
                        .iter()
                        .map(|m| {
                            format!(
                                "        {{\n        HIDKeyboardModifierMappingDst = {};\n        HIDKeyboardModifierMappingSrc = {};\n    }}",
                                m.dst, m.src
                            )
                        })
                        .collect();
                    format!("(\n{}\n)", entries.join(",\n"))
                }
            };
            text.push_str(&format!("{id}   UserKeyMapping   {value}\n"));
        }
        text
    }

    /// 没有服务列表的输出（未设置、空表、有条目，数值为十进制）整段当作一张表。
    #[test]
    fn parse_single_table_output() {
        assert_eq!(parse("(null)", "(null)", OURS), shared(&[], false));
        assert_eq!(parse("(\n)", "(\n)", OURS), shared(&[], false));
        let text = "(\n        {\n        HIDKeyboardModifierMappingDst = 30064771181;\n        HIDKeyboardModifierMappingSrc = 30064771129;\n    }\n)";
        assert_eq!(parse(text, text, OTHER), shared(&[OURS], false));
        let two = format!(
            "(\n    {{\n    HIDKeyboardModifierMappingDst = {};\n    HIDKeyboardModifierMappingSrc = {};\n}},\n    {{\n    HIDKeyboardModifierMappingSrc = {};\n    HIDKeyboardModifierMappingDst = {};\n}}\n)",
            OTHER.dst, OTHER.src, OURS.src, OURS.dst
        );
        assert_eq!(parse(&two, &two, OURS), shared(&[OTHER, OURS], true));
    }

    /// 虚拟机实测：全局写入落在内核服务上，键盘服务一直是 (null)；合并的底表取各服务已有条目的并集。
    #[test]
    fn global_table_held_by_non_keyboard_services() {
        let all = out(&[
            ("10000018b", Some(&[OTHER])),
            ("7cf641c6000001", None),
            ("1000001c2", Some(&[OTHER])),
        ]);
        let keyboards = out(&[("7cf641c6000001", None)]);
        assert_eq!(parse(&all, &keyboards, OURS), shared(&[OTHER], false));
    }

    /// 本机实测：两个键盘服务的表相同、非键盘服务为空表，不算按键盘单独设置。
    #[test]
    fn keyboards_agreeing_is_shared() {
        let all = out(&[
            ("10000075d", Some(&[])),
            ("100021866", Some(&[OTHER])),
            ("100000bf0", Some(&[OTHER])),
        ]);
        let keyboards = out(&[("100021866", Some(&[OTHER])), ("100000bf0", Some(&[OTHER]))]);
        assert_eq!(parse(&all, &keyboards, OURS), shared(&[OTHER], false));
    }

    /// 键盘之间的表不同即按键盘单独设置：从没写过的键盘（(null)）按空表比较，所以只给一个键盘设了映射也能认出。
    #[test]
    fn keyboards_differing_is_per_keyboard() {
        let all = out(&[("1", Some(&[OTHER])), ("2", None)]);
        let keyboards = all.clone();
        assert_eq!(parse(&all, &keyboards, OURS), Tables::PerKeyboard);
        let all = out(&[("1", Some(&[OTHER])), ("2", Some(&[ESC]))]);
        assert_eq!(parse(&all, &all, OURS), Tables::PerKeyboard);
    }

    /// 只差在 TabTile 自己那一条（如后接入的键盘没有它）或条目顺序时，仍算相同。
    #[test]
    fn own_entry_and_order_differences_are_ignored() {
        let all = out(&[("1", Some(&[OURS])), ("2", None)]);
        assert_eq!(parse(&all, &all, OURS), shared(&[OURS], true));
        let all = out(&[("1", Some(&[OURS, OTHER])), ("2", Some(&[OTHER]))]);
        assert_eq!(parse(&all, &all, OURS), shared(&[OURS, OTHER], false));
        let all = out(&[("1", Some(&[OTHER, ESC])), ("2", Some(&[ESC, OTHER]))]);
        assert_eq!(parse(&all, &all, OURS), shared(&[OTHER, ESC], false));
    }

    /// 是否生效看持表的键盘：别的软件之后只改写了键盘服务时，内核服务上残留的自己的条目不算生效；
    /// 键盘都没持表（虚拟机实测）时才看并集。
    #[test]
    fn applied_follows_keyboards_that_hold_a_table() {
        let all = out(&[
            ("k1", Some(&[OTHER])),
            ("k2", Some(&[OTHER])),
            ("s", Some(&[OTHER, OURS])),
        ]);
        let keyboards = out(&[("k1", Some(&[OTHER])), ("k2", Some(&[OTHER]))]);
        assert_eq!(parse(&all, &keyboards, OURS), shared(&[OTHER, OURS], false));
        let all = out(&[("k1", Some(&[OTHER, OURS])), ("k2", Some(&[OTHER]))]);
        assert_eq!(parse(&all, &all, OURS), shared(&[OTHER, OURS], false));
        let all = out(&[("k", None), ("s", Some(&[OURS]))]);
        let keyboards = out(&[("k", None)]);
        assert_eq!(parse(&all, &keyboards, OURS), shared(&[OURS], true));
    }

    fn shared(base: &[Mapping], applied: bool) -> Tables {
        Tables::Shared {
            base: base.to_vec(),
            applied,
        }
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
