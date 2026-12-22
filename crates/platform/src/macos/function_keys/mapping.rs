//! 键盘驱动的 Fn 表先执行，UserKeyMapping 作用于转换后的用途码。
use super::Mapping;
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::Path;
use std::sync::OnceLock;

pub(super) type Owned = BTreeMap<u64, Vec<Mapping>>;

pub(super) fn function_map(text: &str) -> Option<Vec<Mapping>> {
    // IORegistry 用 16 位页码和 16 位用途码，UserKeyMapping 用两个 32 位字段。
    let values = text
        .trim()
        .trim_end_matches(',')
        .split(',')
        .map(|part| {
            let raw = u32::from_str_radix(part.trim().strip_prefix("0x")?, 16).ok()?;
            Some((u64::from(raw >> 16) << 32) | u64::from(raw & 0xffff))
        })
        .collect::<Option<Vec<_>>>()?;
    let mut result = Vec::new();
    for pair in values.chunks(2) {
        let [key, media] = *pair else { return None };
        if !(0x70000003a..=0x700000045).contains(&key) || key == media || media == 0 {
            continue;
        }
        if result
            .iter()
            .any(|m: &Mapping| m.src == media || m.dst == key)
        {
            return None;
        }
        result.push(Mapping {
            src: media,
            dst: key,
        });
    }
    Some(result)
}

/// 从当前表撤掉仍指向本程序目标的条目。其他应用修改或新增的条目原样保留。
pub(super) fn remove(current: &[Mapping], owned: &[Mapping]) -> Vec<Mapping> {
    current
        .iter()
        .copied()
        .filter(|m| !owned.contains(m))
        .collect()
}

/// 已有源或目标发生冲突时让出该键，不覆盖和认领其他程序的条目。
pub(super) fn additions(
    current: &[Mapping],
    available: &[Mapping],
    selected: &[u64],
) -> Vec<Mapping> {
    available
        .iter()
        .copied()
        .filter(|m| {
            selected.contains(&m.dst)
                && !current.iter().any(|other| {
                    other.src == m.src
                        || other.src == m.dst
                        || other.dst == m.dst
                        || other.dst == m.src
                })
        })
        .collect()
}

/// 写入前发现其他程序改了同一张表时，本次未写入，撤销时不能删除对方的映射。
/// 已经发起写入但结果不明时保留记录，恢复时以当前表为准。
pub(super) fn record_result(owned: &mut Owned, id: u64, result: Option<bool>) -> bool {
    if result.is_none() {
        owned.remove(&id);
    }
    result == Some(true)
}

fn boot() -> io::Result<&'static str> {
    static ID: OnceLock<Option<String>> = OnceLock::new();
    ID.get_or_init(|| {
        let out = std::process::Command::new("/usr/sbin/sysctl")
            .args(["-n", "kern.bootsessionuuid"])
            .output()
            .ok()?;
        let id = String::from_utf8(out.stdout).ok()?.trim().to_owned();
        (out.status.success() && !id.is_empty()).then_some(id)
    })
    .as_deref()
    .ok_or_else(|| io::Error::other("boot session unavailable"))
}

pub(super) fn save(path: &Path, owned: &Owned) -> io::Result<()> {
    if owned.is_empty() {
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        };
    }
    let mut text = format!("{}\n", boot()?);
    for (id, maps) in owned {
        for m in maps {
            text.push_str(&format!("{id} {} {}\n", m.src, m.dst));
        }
    }
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("no recovery directory"))?;
    std::fs::create_dir_all(dir)?;
    // 只向自己新建的文件写入，不能跟随同名临时路径上的符号链接。
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = std::fs::File::create_new(&tmp)?;
    let result = file
        .write_all(text.as_bytes())
        .and_then(|()| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

pub(super) fn load(path: &Path) -> io::Result<Owned> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Owned::new()),
        Err(e) => return Err(e),
    };
    parse(&text, boot()?).ok_or_else(|| io::Error::other("bad function key recovery file"))
}

fn parse(text: &str, boot: &str) -> Option<Owned> {
    let mut lines = text.lines();
    let mut result = Owned::new();
    if lines.next()? != boot {
        return Some(result);
    }
    for line in lines {
        let mut fields = line.split_whitespace();
        let id = fields.next()?.parse().ok()?;
        let src = fields.next()?.parse().ok()?;
        let dst = fields.next()?.parse().ok()?;
        if fields.next().is_some() || !(0x70000003a..=0x700000045).contains(&dst) {
            return None;
        }
        result.entry(id).or_default().push(Mapping { src, dst });
    }
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn separate_devices_and_restore() {
        let caps = Mapping {
            src: 0x700000039,
            dst: 0x70000006d,
        };
        for (usage, src) in [("0x000c0221", 0x0c00000221), ("0xff010004", 0xff0100000004)] {
            let table = function_map(&format!("0x0007003d,{usage},0x00070040,0x000c00b4")).unwrap();
            let f4 = Mapping {
                src,
                dst: 0x70000003d,
            };
            assert_eq!(table[0], f4);
            assert_eq!(additions(&[caps], &table, &[f4.dst]), vec![f4]);
            assert!(additions(&[caps, f4], &table, &[f4.dst]).is_empty());
            let other = Mapping {
                src,
                dst: 0x70000006b,
            };
            assert!(additions(&[other], &table, &[f4.dst]).is_empty());
            assert_eq!(remove(&[caps, f4, table[1]], &[f4]), vec![caps, table[1]]);
            assert_eq!(remove(&[caps, other], &[f4]), vec![caps, other]);
        }
    }

    #[test]
    fn every_subset_of_the_top_row() {
        let table: Vec<_> = (0..12)
            .map(|i| Mapping {
                src: 0xc00000020 + i,
                dst: 0x70000003a + i,
            })
            .collect();
        for mask in 0_u16..4096 {
            let selected: Vec<_> = table
                .iter()
                .enumerate()
                .filter(|(i, _)| mask & (1 << i) != 0)
                .map(|(_, m)| m.dst)
                .collect();
            let own = additions(&[], &table, &selected);
            assert_eq!(own.iter().map(|m| m.dst).collect::<Vec<_>>(), selected);
            assert!(remove(&own, &own).is_empty());
        }
    }

    #[test]
    fn no_ownership_if_preflight_changed() {
        let pair = Mapping {
            src: 0xc00000221,
            dst: 0x70000003d,
        };
        let mut own = Owned::from([(1, vec![pair]), (2, vec![pair])]);
        assert!(!record_result(&mut own, 1, None));
        assert!(!own.contains_key(&1));
        assert!(!record_result(&mut own, 2, Some(false)));
        assert_eq!(own[&2], vec![pair]);
        assert!(record_result(&mut own, 2, Some(true)));
    }

    #[test]
    fn recovery_file_roundtrip_and_failure() {
        let root = std::env::temp_dir().join(format!("tabtile-fn-test-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let file = root.join("function-keys.recovery");
        let rows = Owned::from([(
            1,
            vec![Mapping {
                src: 0xc00000221,
                dst: 0x70000003d,
            }],
        )]);
        assert!(load(&file).unwrap().is_empty());
        let other = root.join("other");
        std::fs::write(&other, b"untouched").unwrap();
        let tmp = file.with_extension(format!("{}.tmp", std::process::id()));
        std::os::unix::fs::symlink(&other, &tmp).unwrap();
        assert_eq!(
            save(&file, &rows).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(std::fs::read(&other).unwrap(), b"untouched");
        std::fs::remove_file(tmp).unwrap();
        std::fs::remove_file(other).unwrap();
        save(&file, &rows).unwrap();
        assert_eq!(load(&file).unwrap(), rows);
        assert!(save(&file.join("bad"), &rows).is_err());
        assert_eq!(load(&file).unwrap(), rows);
        save(&file, &Owned::new()).unwrap();
        assert!(!file.exists());
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn malformed_map_or_stale_journal() {
        assert!(function_map("0x0007003d").is_none());
        assert!(function_map("0x7003d,0xc0221,0x70040,0xc0221").is_none());
        assert!(parse("boot\n1 2 3\n", "boot").is_none());
        assert!(parse("old\n1 2 3\n", "boot").unwrap().is_empty());
        assert_eq!(
            parse("boot\n10 51539608097 30064771133\n", "boot").unwrap()[&10][0].dst,
            0x70000003d
        );
    }
}
