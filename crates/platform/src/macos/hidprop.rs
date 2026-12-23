//! 读写系统的键位映射表：全局表，以及每个输入设备服务自己的表。`hidutil` 命令不能指定某一个服务
//! （同型号的两个键盘各项属性都相同），所以直接用 IOKit 的接口。

use std::ffi::c_void;
use std::ptr::NonNull;

use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFRetained, CFString, CFType, Type};

use super::hidmap::{Mapping, Service, Tables, Writes};

const KEY: &str = "UserKeyMapping";
const SRC: &str = "HIDKeyboardModifierMappingSrc";
const DST: &str = "HIDKeyboardModifierMappingDst";

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOHIDEventSystemClientCreateSimpleClient(allocator: *const c_void) -> *mut CFType;
    fn IOHIDEventSystemClientCopyServices(client: &CFType) -> *mut CFArray;
    fn IOHIDEventSystemClientCopyProperty(client: &CFType, key: &CFString) -> *mut CFType;
    fn IOHIDEventSystemClientSetProperty(client: &CFType, key: &CFString, value: &CFArray) -> u8;
    fn IOHIDServiceClientConformsTo(service: &CFType, usage_page: u32, usage: u32) -> i32;
    fn IOHIDServiceClientGetRegistryID(service: &CFType) -> *mut CFType;
    fn IOHIDServiceClientCopyProperty(service: &CFType, key: &CFString) -> *mut CFType;
    fn IOHIDServiceClientSetProperty(service: &CFType, key: &CFString, value: &CFArray) -> u8;
}

/// 接管系统接口按“创建 / 复制”规则返回的引用；空指针为 `None`。
fn owned<T: Type>(p: *mut T) -> Option<CFRetained<T>> {
    // SAFETY: 调用方只传入上面几个 Create / Copy 函数的返回值，引用归调用方。
    NonNull::new(p).map(|p| unsafe { CFRetained::from_raw(p) })
}

/// 输入事件系统的连接与当时的各个服务。
pub(super) struct HidSystem {
    client: CFRetained<CFType>,
    services: Vec<(u64, CFRetained<CFType>)>,
}

impl HidSystem {
    /// 打开连接并列出服务；失败时为 `None`。
    pub(super) fn open() -> Option<HidSystem> {
        // SAFETY: 空的分配器表示用默认的。
        let client = owned(unsafe { IOHIDEventSystemClientCreateSimpleClient(std::ptr::null()) });
        // SAFETY: client 为有效的连接。
        let list = client
            .as_ref()
            .and_then(|c| owned(unsafe { IOHIDEventSystemClientCopyServices(c) }));
        let (Some(client), Some(list)) = (client, list) else {
            log::error!("hyper: 打不开输入事件系统，读写不了键位映射");
            return None;
        };
        // SAFETY: 数组元素都是服务对象（CFType）。
        let list: &CFArray<CFType> = unsafe { list.cast_unchecked() };
        let services = list
            .iter()
            .filter_map(|s| Some((registry_id(&s)?, s)))
            .collect();
        Some(HidSystem { client, services })
    }

    /// 现有的映射表。
    pub(super) fn tables(&self) -> Tables {
        let key = CFString::from_static_str(KEY);
        // SAFETY: client 与各服务在 self 存续期间有效。
        unsafe {
            Tables {
                global: owned(IOHIDEventSystemClientCopyProperty(&self.client, &key))
                    .and_then(|v| table(&v))
                    .unwrap_or_default(),
                services: self
                    .services
                    .iter()
                    .map(|(id, s)| Service {
                        id: *id,
                        // 用途页 1（通用桌面）、用途 6（键盘）。
                        keyboard: IOHIDServiceClientConformsTo(s, 1, 6) != 0,
                        table: owned(IOHIDServiceClientCopyProperty(s, &key))
                            .and_then(|v| table(&v)),
                    })
                    .collect(),
            }
        }
    }

    /// 按 `w` 写入，返回全局表是否写成。单个服务写不进去只记日志：它可能刚被拔掉。
    pub(super) fn write(&self, w: &Writes) -> bool {
        let key = CFString::from_static_str(KEY);
        // SAFETY: 同 `tables`。
        unsafe {
            if let Some(global) = &w.global
                && IOHIDEventSystemClientSetProperty(&self.client, &key, &array(global)) == 0
            {
                log::error!("hyper: 写入键位映射失败");
                return false;
            }
            for (id, list) in &w.services {
                let found = self.services.iter().find(|(i, _)| i == id);
                if !found
                    .is_some_and(|(_, s)| IOHIDServiceClientSetProperty(s, &key, &array(list)) != 0)
                {
                    log::warn!("hyper: 写入服务 {id:#x} 的键位映射失败");
                }
            }
        }
        true
    }
}

/// 服务的登记号。
fn registry_id(service: &CFType) -> Option<u64> {
    // SAFETY: service 有效；返回的引用归服务所有，读完即不再使用。
    let id = unsafe { IOHIDServiceClientGetRegistryID(service).as_ref() }?;
    id.downcast_ref::<CFNumber>()?.as_i64().map(|v| v as u64)
}

/// 属性值里的映射条目；不是数组时为 `None`，缺字段的条目跳过。
fn table(value: &CFType) -> Option<Vec<Mapping>> {
    // SAFETY: 该属性的数组元素都是 CFType。
    let list: &CFArray<CFType> = unsafe { value.downcast_ref::<CFArray>()?.cast_unchecked() };
    let (src, dst) = (
        CFString::from_static_str(SRC),
        CFString::from_static_str(DST),
    );
    let entry = |item: CFRetained<CFType>| {
        let d = item.downcast_ref::<CFDictionary>()?;
        // SAFETY: 条目的键为字符串，值为 CFType。
        let d: &CFDictionary<CFString, CFType> = unsafe { d.cast_unchecked() };
        let field = |k: &CFString| Some(d.get(k)?.downcast_ref::<CFNumber>()?.as_i64()? as u64);
        Some(Mapping {
            src: field(&src)?,
            dst: field(&dst)?,
        })
    };
    Some(list.iter().filter_map(entry).collect())
}

/// 映射条目对应的属性值。
fn array(list: &[Mapping]) -> CFRetained<CFArray> {
    let (src, dst) = (
        CFString::from_static_str(SRC),
        CFString::from_static_str(DST),
    );
    let items: Vec<_> = list
        .iter()
        .map(|m| {
            let (s, d) = (
                CFNumber::new_i64(m.src as i64),
                CFNumber::new_i64(m.dst as i64),
            );
            CFDictionary::from_slices(&[&*src, &*dst], &[&*s, &*d])
        })
        .collect();
    let array = CFArray::from_retained_objects(&items);
    // SAFETY: 只是去掉元素类型。
    unsafe { CFRetained::cast_unchecked(array) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 写给系统的值再读回来不变（含空表）；不是数组的值读不出，缺字段的条目跳过。
    #[test]
    fn mapping_values_round_trip() {
        let list = [
            Mapping {
                src: 0x7000000E6,
                dst: 0x70000006F,
            },
            Mapping {
                src: 0xFF0000000003,
                dst: 0x700000039,
            },
        ];
        assert_eq!(table(&array(&list)), Some(list.to_vec()));
        assert_eq!(table(&array(&[])), Some(vec![]));
        assert_eq!(table(&CFNumber::new_i64(1)), None);
        let partial = CFDictionary::from_slices(
            &[&*CFString::from_static_str(SRC)],
            &[&*CFNumber::new_i64(1)],
        );
        assert_eq!(
            table(&CFArray::from_retained_objects(&[partial])),
            Some(vec![])
        );
    }
}
