//! Query CoreAudio metadata without opening a stream or changing a Bluetooth profile.
use super::{MIC_WATCH_STOP, inventory::Inventory};
use coreaudio_sys as ca;
use std::{
    collections::BTreeMap,
    ffi::{CStr, c_void},
    mem::{offset_of, size_of},
    ptr,
    sync::{Mutex, atomic::Ordering},
    thread,
    time::Duration,
};
type Address = ca::AudioObjectPropertyAddress;
const SYSTEM: u32 = ca::kAudioObjectSystemObject;
fn global(selector: u32) -> Address {
    Address {
        mSelector: selector,
        mScope: ca::kAudioObjectPropertyScopeGlobal,
        mElement: ca::kAudioObjectPropertyElementMain,
    }
}
fn layout() -> Address {
    Address {
        mScope: ca::kAudioObjectPropertyScopeInput,
        ..global(ca::kAudioDevicePropertyStreamConfiguration)
    }
}

// Only IDs and input layouts use this reader. A hot-plug between the two calls
// can invalidate the size. In that case discard the read and retry on the next scan.
fn words(object: u32, field: &Address) -> Option<Vec<u32>> {
    let mut bytes = 0;
    // SAFETY: no qualifier, valid address and writable byte count for both calls.
    let status =
        unsafe { ca::AudioObjectGetPropertyDataSize(object, field, 0, ptr::null(), &mut bytes) };
    if status != 0 || bytes > 16 * 1024 * 1024 || !bytes.is_multiple_of(4) {
        return None;
    }
    if bytes == 0 {
        return Some(vec![]);
    }
    // AudioBufferList contains pointer fields, so the allocation needs 8-byte alignment.
    let mut aligned = vec![0u64; (bytes as usize).div_ceil(8)];
    let capacity = bytes;
    let status = unsafe {
        ca::AudioObjectGetPropertyData(
            object,
            field,
            0,
            ptr::null(),
            &mut bytes,
            aligned.as_mut_ptr().cast(),
        )
    };
    if status != 0 || bytes > capacity || !bytes.is_multiple_of(4) {
        return None;
    }
    // SAFETY: zero-initialized, aligned storage with the byte count checked above.
    let values =
        unsafe { std::slice::from_raw_parts(aligned.as_ptr().cast::<u32>(), bytes as usize / 4) };
    Some(values.to_vec())
}
fn input_widths(id: u32) -> Option<Vec<u32>> {
    let raw = words(id, &layout())?;
    let buffers = *raw.first()? as usize;
    let start = offset_of!(ca::AudioBufferList, mBuffers) / 4;
    let stride = size_of::<ca::AudioBuffer>() / 4;
    let data = raw.get(start..)?;
    if buffers > data.len() / stride {
        return None;
    }
    Some(
        data.chunks_exact(stride)
            .take(buffers)
            .map(|b| b[offset_of!(ca::AudioBuffer, mNumberChannels) / 4])
            .collect(),
    )
}

struct OwnedName(ca::CFStringRef);
impl Drop for OwnedName {
    fn drop(&mut self) {
        unsafe { ca::CFRelease(self.0.cast()) }
    }
}
fn label(id: u32) -> Option<String> {
    let mut reference: ca::CFStringRef = ptr::null();
    let mut bytes = size_of::<ca::CFStringRef>() as u32;
    let field = global(ca::kAudioObjectPropertyName);
    // SAFETY: the name property returns a retained CFString, released by OwnedName.
    let status = unsafe {
        ca::AudioObjectGetPropertyData(
            id,
            &field,
            0,
            ptr::null(),
            &mut bytes,
            ptr::addr_of_mut!(reference).cast(),
        )
    };
    if status != 0 || bytes as usize != size_of::<ca::CFStringRef>() || reference.is_null() {
        return None;
    }
    let owned = OwnedName(reference);
    let encoding = ca::kCFStringEncodingUTF8;
    let size =
        unsafe { ca::CFStringGetMaximumSizeForEncoding(ca::CFStringGetLength(owned.0), encoding) }
            .checked_add(1)?;
    if !(1..=1_048_576).contains(&size) {
        return None;
    }
    let mut utf8 = vec![0u8; size as usize];
    if unsafe { ca::CFStringGetCString(owned.0, utf8.as_mut_ptr().cast(), size, encoding) } == 0 {
        return None;
    }
    Some(
        CStr::from_bytes_until_nul(&utf8)
            .ok()?
            .to_string_lossy()
            .into_owned(),
    )
}
fn scan() -> Option<(Inventory, Vec<u32>)> {
    let ids = words(SYSTEM, &global(ca::kAudioHardwarePropertyDevices))?;
    let primary = words(
        SYSTEM,
        &global(ca::kAudioHardwarePropertyDefaultInputDevice),
    )
    .and_then(|v| v.first().copied());
    let mut inputs = Inventory::new(primary);
    for &id in &ids {
        if let Some(widths) = input_widths(id) {
            inputs.observe(id, widths, || label(id));
        }
    }
    Some((inputs, ids))
}
pub fn microphones() -> Vec<String> {
    scan().map_or_else(Vec::new, |(inputs, _)| inputs.names())
}

// No per-registration context pointer can outlive the worker. A missed wake-up
// is harmless because each pass reconciles the complete inventory.
static WORKER: Mutex<Option<thread::Thread>> = Mutex::new(None);
unsafe extern "C" fn notify(_: u32, _: u32, _: *const Address, _: *mut c_void) -> ca::OSStatus {
    if let Ok(worker) = WORKER.try_lock()
        && let Some(active) = worker.as_ref()
    {
        active.unpark();
    }
    0
}
struct Subscription {
    object: u32,
    field: Address,
}
impl Subscription {
    fn attach(object: u32, field: Address) -> Option<Self> {
        let code = unsafe {
            ca::AudioObjectAddPropertyListener(object, &field, Some(notify), ptr::null_mut())
        };
        if code != 0 {
            return None;
        }
        Some(Self { object, field })
    }
}
impl Drop for Subscription {
    fn drop(&mut self) {
        unsafe {
            ca::AudioObjectRemovePropertyListener(
                self.object,
                &self.field,
                Some(notify),
                ptr::null_mut(),
            );
        }
    }
}
struct Registration;
impl Drop for Registration {
    fn drop(&mut self) {
        WORKER.lock().unwrap_or_else(|p| p.into_inner()).take();
    }
}
pub fn watch_microphones(publish: impl Fn(Vec<String>) + Send + 'static) {
    let mut slot = WORKER.lock().unwrap_or_else(|p| p.into_inner());
    if slot.is_some() {
        return;
    }
    MIC_WATCH_STOP.store(false, Ordering::Release);
    if let Ok(handle) = thread::Builder::new()
        .name("oddlyvoice-inputs".into())
        .spawn(move || {
            let _registration = Registration;
            let _routes = [
                ca::kAudioHardwarePropertyDefaultInputDevice,
                ca::kAudioHardwarePropertyDevices,
            ]
            .map(|key| Subscription::attach(SYSTEM, global(key)));
            let mut watches = BTreeMap::new();
            let mut last = None;
            while !MIC_WATCH_STOP.load(Ordering::Acquire) {
                if let Some((inventory, mut ids)) = scan() {
                    ids.sort_unstable();
                    watches.retain(|id, _| ids.binary_search(id).is_ok());
                    for id in ids {
                        if let std::collections::btree_map::Entry::Vacant(entry) = watches.entry(id)
                            && let Some(listener) = Subscription::attach(id, layout())
                        {
                            entry.insert(listener);
                        }
                    }
                    if let Some(names) = inventory.update(&mut last) {
                        publish(names);
                    }
                }
                thread::park_timeout(Duration::from_secs(2));
            }
        })
    {
        *slot = Some(handle.thread().clone());
    }
}
#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "requires macOS audio hardware"]
    fn live_device_monitor_without_capture() {
        let (tx, rx) = std::sync::mpsc::channel();
        super::watch_microphones(move |names| {
            let _ = tx.send(names);
        });
        let first = rx.recv_timeout(std::time::Duration::from_secs(5));
        super::super::stop_watch_microphones();
        assert!(first.is_ok());
    }
}
