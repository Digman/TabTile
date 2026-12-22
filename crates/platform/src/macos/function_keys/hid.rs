//! 每次只通过已枚举的键盘服务句柄读写。不把一把键盘的映射表复制给另一把。
use super::Mapping;
use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use std::ffi::c_void;
use std::ptr::NonNull;

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOHIDEventSystemClientCreateSimpleClient(alloc: *const c_void) -> Option<NonNull<CFType>>;
    fn IOHIDEventSystemClientCopyServices(client: &CFType) -> Option<NonNull<CFArray<CFType>>>;
    fn IOHIDServiceClientConformsTo(service: &CFType, page: u32, usage: u32) -> u32;
    fn IOHIDServiceClientGetRegistryID(service: &CFType) -> Option<NonNull<CFNumber>>;
    fn IOHIDServiceClientCopyProperty(service: &CFType, key: &CFString) -> Option<NonNull<CFType>>;
    fn IOHIDServiceClientSetProperty(service: &CFType, key: &CFString, value: &CFType) -> bool;
    fn IORegistryEntryIDMatching(id: u64) -> *mut c_void;
    fn IOServiceGetMatchingService(port: u32, matching: *mut c_void) -> u32;
    fn IORegistryEntryCreateCFProperty(
        entry: u32,
        key: &CFString,
        alloc: *const c_void,
        options: u32,
    ) -> Option<NonNull<CFType>>;
    fn IOObjectRelease(obj: u32) -> i32;
}

pub(super) struct Client(CFRetained<CFType>);

pub(super) struct Keyboard {
    pub id: u64,
    service: CFRetained<CFType>,
}

impl Client {
    pub fn new() -> Option<Self> {
        // SAFETY: 默认分配器，Create 返回 +1 的客户端。
        unsafe {
            Some(Self(CFRetained::from_raw(
                IOHIDEventSystemClientCreateSimpleClient(std::ptr::null())?,
            )))
        }
    }
    pub fn keyboards(&self) -> Option<Vec<Keyboard>> {
        // SAFETY: Copy 返回持有服务对象的 +1 数组。只对其中的服务调用 HID 接口。
        let all = unsafe { CFRetained::from_raw(IOHIDEventSystemClientCopyServices(&self.0)?) };
        let mut devices = Vec::new();
        for service in all.iter() {
            // SAFETY: Get 返回的数字在服务引用存活时有效。
            let id = unsafe {
                if IOHIDServiceClientConformsTo(&service, 1, 6) == 0 {
                    continue;
                }
                IOHIDServiceClientGetRegistryID(&service)?
                    .as_ref()
                    .as_i64()?
            };
            let k = Keyboard {
                id: u64::try_from(id).ok()?,
                service,
            };
            if k.string("Product")
                .is_some_and(|s| s.starts_with("Karabiner DriverKit VirtualHIDKeyboard"))
            {
                continue;
            }
            devices.push(k);
        }
        Some(devices)
    }
}

fn decode(array: &CFArray<CFType>) -> Option<Vec<Mapping>> {
    let src = CFString::from_str("HIDKeyboardModifierMappingSrc");
    let dst = CFString::from_str("HIDKeyboardModifierMappingDst");
    array
        .iter()
        .map(|item| {
            let dict = item.downcast::<CFDictionary>().ok()?;
            // SAFETY: HID 属性列表的字典键值都是 CF 对象，在下方检查数值类型。
            let dict: &CFDictionary<CFType, CFType> = unsafe { dict.cast_unchecked() };
            if dict.len() != 2 {
                return None;
            }
            // 不对外部属性猜测值类型，也不丢掉不认识的字段。
            let read = |key: &CFType| {
                let n = dict.get(key)?.downcast::<CFNumber>().ok()?.as_i64()?;
                u64::try_from(n).ok()
            };
            Some(Mapping {
                src: read(&src)?,
                dst: read(&dst)?,
            })
        })
        .collect()
}

fn encode(list: &[Mapping]) -> CFRetained<CFArray<CFDictionary<CFString, CFNumber>>> {
    let src = CFString::from_str("HIDKeyboardModifierMappingSrc");
    let dst = CFString::from_str("HIDKeyboardModifierMappingDst");
    let entries: Vec<_> = list
        .iter()
        .map(|m| {
            let a = CFNumber::new_i64(m.src as i64);
            let b = CFNumber::new_i64(m.dst as i64);
            CFDictionary::from_slices(&[&*src, &*dst], &[&*a, &*b])
        })
        .collect();
    CFArray::from_retained_objects(&entries)
}

impl Keyboard {
    fn property(&self, key: &str) -> Option<CFRetained<CFType>> {
        // SAFETY: 服务在调用期间存活，Copy 返回值归调用者。
        unsafe {
            Some(CFRetained::from_raw(IOHIDServiceClientCopyProperty(
                &self.service,
                &CFString::from_str(key),
            )?))
        }
    }
    fn string(&self, key: &str) -> Option<String> {
        Some(self.property(key)?.downcast::<CFString>().ok()?.to_string())
    }

    /// 服务过滤器未必公开这一属性，从同一 RegistryID 的驱动读取物理顶行表。
    pub fn function_map(&self) -> Option<String> {
        let key = CFString::from_str("FnFunctionUsageMap");
        // SAFETY: Matching 字典由 GetMatchingService 消费，服务句柄与属性各释放一次。
        let value = unsafe {
            let query = IORegistryEntryIDMatching(self.id);
            if query.is_null() {
                return None;
            }
            let entry = IOServiceGetMatchingService(0, query);
            if entry == 0 {
                return None;
            }
            let p = IORegistryEntryCreateCFProperty(entry, &key, std::ptr::null(), 0);
            IOObjectRelease(entry);
            CFRetained::from_raw(p?)
        };
        Some(value.downcast::<CFString>().ok()?.to_string())
    }

    pub fn read(&self) -> Option<Vec<Mapping>> {
        match self.property("UserKeyMapping") {
            Some(value) => {
                let array = value.downcast::<CFArray>().ok()?;
                // SAFETY: HID 属性列表只能含 CF 对象，逐项验证字典结构。
                decode(unsafe { array.cast_unchecked() })
            }
            // 从未设置过的键盘返回空属性。必须能确认服务仍在线。
            None => self.string("Product").map(|_| Vec::new()),
        }
    }

    /// 返回 None 表示写入前快照已改变，尚未调用系统写入。Some(false) 表示结果未确认。
    pub fn replace(&self, before: &[Mapping], after: &[Mapping]) -> Option<bool> {
        let value = encode(after);
        if self.read().as_deref() != Some(before) {
            return None;
        }
        // SAFETY: 此处限定一个服务，属性是不可变字典数组，调用期间持有所有引用。
        let ok = unsafe {
            IOHIDServiceClientSetProperty(
                &self.service,
                &CFString::from_str("UserKeyMapping"),
                &value,
            )
        };
        let checked = self.read().is_some_and(|read| {
            read.len() == after.len() && after.iter().all(|m| read.contains(m))
        });
        Some(ok && checked)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// 真机只读检查，普通测试不要求接入物理键盘。
    #[test]
    #[ignore = "requires a macOS keyboard with a top-row map"]
    fn inspect_physical_keyboards() {
        let client = Client::new().unwrap();
        let mut count = 0;
        for k in client.keyboards().unwrap() {
            let Some(raw) = k.function_map() else {
                continue;
            };
            let entries = super::super::mapping::function_map(&raw).unwrap();
            let user = k.read().expect("read mapping without editing it");
            println!(
                "{}: top row {}, F4 source {:?}, user entries {}",
                k.string("Product").unwrap_or_default(),
                entries.len(),
                entries
                    .iter()
                    .find(|m| m.dst == 0x70000003d)
                    .map(|m| format!("{:#x}", m.src)),
                user.len()
            );
            count += 1;
        }
        assert!(count > 0);
    }
    #[test]
    fn mapping_dictionary_round_trip() {
        let expected = [
            Mapping {
                src: 0xff0100000004,
                dst: 0x70000003d,
            },
            Mapping {
                src: 0x700000039,
                dst: 0x70000006d,
            },
        ];
        let list = encode(&expected);
        // SAFETY: 刚构造的字典数组的元素都是 CFType。
        assert_eq!(
            decode(unsafe { list.cast_unchecked() }),
            Some(expected.to_vec())
        );
    }
}
