//! 系统键位映射表（`UserKeyMapping`）与 Hyper Key 恢复记录的纯函数：合并、撤销、算出要写的表、读写记录。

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

/// 一个输入设备服务（键盘、触控板、按钮等各有一个或多个）的映射表。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Service {
    /// 登记号，写入时据此找到同一个服务。
    pub id: u64,
    pub keyboard: bool,
    /// `None` 为没有自己的表（有的虚拟键盘不保存，全局表照样对它生效）。
    pub table: Option<Vec<Mapping>>,
}

/// 系统现有的映射表。写全局表会同时覆盖所有服务的表，之后接入的键盘也套用它；别的软件可能只改某一个键盘的表，
/// 所以各服务的表可以互不相同。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tables {
    pub global: Vec<Mapping>,
    pub services: Vec<Service>,
}

/// 要写入的表：先写全局表（`None` 为不用写），再逐个写服务的表。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Writes {
    pub global: Option<Vec<Mapping>>,
    pub services: Vec<(u64, Vec<Mapping>)>,
}

impl Tables {
    /// `ours` 是否在生效：每个有表的键盘都要有它；键盘都没有自己的表时看全局表。
    pub fn applied(&self, ours: Mapping) -> bool {
        let mut held = self
            .services
            .iter()
            .filter(|s| s.keyboard)
            .filter_map(|s| s.table.as_ref())
            .peekable();
        if held.peek().is_some() {
            held.all(|t| t.contains(&ours))
        } else {
            self.global.contains(&ours)
        }
    }

    /// 对全局表和每个服务的表各做一次 `change`，算出要写的部分。写全局表会盖掉各服务的表，与它不同的都要写回；
    /// 这样每张表只有 `change` 改动的条目会变，别的软件只给某个键盘设的映射不会带到其他键盘上。
    pub fn changed(&self, change: impl Fn(&[Mapping]) -> Vec<Mapping>) -> Writes {
        let global = Some(change(&self.global)).filter(|g| *g != self.global);
        let services = self
            .services
            .iter()
            .filter_map(|s| {
                let table = s.table.as_ref()?;
                let want = change(table);
                (want != *global.as_ref().unwrap_or(table)).then_some((s.id, want))
            })
            .collect();
        Writes { global, services }
    }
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

    /// 别的软件把 Tab 映射成 Esc。
    const TAB: Mapping = Mapping {
        src: 0x70000002B,
        dst: 0x700000029,
    };

    /// 登记号从 1 起的键盘服务。
    fn keyboards(tables: &[Option<&[Mapping]>]) -> Vec<Service> {
        (1..)
            .zip(tables)
            .map(|(id, t)| Service {
                id,
                keyboard: true,
                table: t.map(<[Mapping]>::to_vec),
            })
            .collect()
    }

    /// 写入后的样子：全局表盖掉所有有表的服务，再逐个写回。
    fn written(before: &Tables, w: &Writes) -> Tables {
        let mut after = before.clone();
        if let Some(g) = &w.global {
            after.global = g.clone();
            for t in after.services.iter_mut().filter_map(|s| s.table.as_mut()) {
                *t = g.clone();
            }
        }
        for (id, table) in &w.services {
            let s = after.services.iter_mut().find(|s| s.id == *id).unwrap();
            s.table = Some(table.clone());
        }
        after
    }

    /// 是否生效看有表的键盘：缺在一个键盘上就不算，别的服务上残留的不算；键盘都没有自己的表时看全局表。
    #[test]
    fn applied_needs_every_keyboard_that_holds_a_table() {
        let tables = |global: &[Mapping], list: &[Option<&[Mapping]>]| Tables {
            global: global.to_vec(),
            services: keyboards(list),
        };
        let both = tables(&[OURS], &[Some(&[OURS]), Some(&[OTHER, OURS]), None]);
        assert!(both.applied(OURS));
        assert!(!tables(&[OURS], &[Some(&[OURS]), Some(&[OTHER])]).applied(OURS));
        assert!(!tables(&[OURS], &[Some(&[])]).applied(OURS));
        assert!(tables(&[OURS], &[None]).applied(OURS));
        assert!(!tables(&[OTHER], &[None]).applied(OURS));
        let mut mouse = tables(&[], &[Some(&[]), Some(&[OURS])]);
        mouse.services[1].keyboard = false;
        assert!(!mouse.applied(OURS));
    }

    /// 各键盘的表都与全局表相同时只写一次全局表；已经是想要的样子时什么都不写。
    #[test]
    fn matching_tables_need_one_global_write() {
        let before = Tables {
            global: vec![OTHER],
            services: keyboards(&[Some(&[OTHER]), Some(&[OTHER]), None]),
        };
        let w = before.changed(|t| merged(t, OURS).0);
        assert_eq!(
            w,
            Writes {
                global: Some(vec![OTHER, OURS]),
                services: vec![],
            }
        );
        let none = Writes {
            global: None,
            services: vec![],
        };
        assert_eq!(written(&before, &w).changed(|t| merged(t, OURS).0), none);
    }

    /// 各键盘的表不同时，写入与撤销都只增删自己的条目：别的软件只给一个键盘设的映射不会带到其他键盘上，也不会丢。
    #[test]
    fn differing_tables_only_gain_and_lose_own_entry() {
        let before = Tables {
            global: vec![OTHER],
            services: keyboards(&[Some(&[]), Some(&[OTHER]), Some(&[OTHER, TAB]), None]),
        };
        let on = written(&before, &before.changed(|t| merged(t, OURS).0));
        assert_eq!(
            on,
            Tables {
                global: vec![OTHER, OURS],
                services: keyboards(&[
                    Some(&[OURS]),
                    Some(&[OTHER, OURS]),
                    Some(&[OTHER, TAB, OURS]),
                    None,
                ]),
            }
        );
        assert!(on.applied(OURS));
        let off = on.changed(|t| restored(t, ours_record(None)));
        assert_eq!(written(&on, &off), before);
    }

    /// 写入之后别的软件又改掉了一个键盘的表：重新写入只补这一个键盘，不动全局表和其他键盘。
    #[test]
    fn missing_entry_is_added_to_that_keyboard_only() {
        let before = Tables {
            global: vec![OURS],
            services: keyboards(&[Some(&[OURS]), Some(&[TAB])]),
        };
        assert_eq!(
            before.changed(|t| merged(t, OURS).0),
            Writes {
                global: None,
                services: vec![(2, vec![TAB, OURS])],
            }
        );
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
