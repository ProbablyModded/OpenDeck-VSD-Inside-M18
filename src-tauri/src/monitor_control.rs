//! Native external-monitor DDC/CI control. No BetterDisplay, m1ddc, or
//! simulated keyboard shortcut is involved in the action path.
//!
//! Apple Silicon currently exposes this bus through private IOAVService
//! symbols in CoreDisplay. Resolve them at runtime so a future macOS without
//! those symbols reports an action error rather than preventing app launch.

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use std::sync::{LazyLock, Mutex};

const VCP_BRIGHTNESS: u8 = 0x10;
const VCP_INPUT_STANDARD: u8 = 0x60;
const VCP_INPUT_LG_ALT: u8 = 0xF4;
const STANDARD_DATA_ADDRESS: u8 = 0x51;
const LG_ALT_DATA_ADDRESS: u8 = 0x50;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MonitorInfo {
	pub id: String,
	pub name: String,
	pub serial: String,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum InputMode {
	Standard,
	LgAlt,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InputTarget {
	#[serde(default)]
	pub display_id: String,
	pub mode: InputMode,
	pub value: u16,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum BrightnessOperation {
	Increase,
	Decrease,
	Set,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrightnessAction {
	#[serde(default)]
	pub display_id: String,
	pub operation: BrightnessOperation,
	pub amount: u8,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BrightnessReading {
	pub percent: u8,
	pub current: u16,
	pub maximum: u16,
}

static DDC_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

fn write_packet(vcp: u8, value: u16, data_address: u8) -> [u8; 6] {
	let [high, low] = value.to_be_bytes();
	let mut packet = [0x84, 0x03, vcp, high, low, 0];
	packet[5] = packet[..5].iter().fold(0x6e ^ data_address, |checksum, byte| checksum ^ byte);
	packet
}

fn read_packet(vcp: u8, data_address: u8) -> [u8; 4] {
	let mut packet = [0x82, 0x01, vcp, 0];
	packet[3] = packet[..3].iter().fold(0x6e ^ data_address, |checksum, byte| checksum ^ byte);
	packet
}

fn parse_vcp_reply(reply: &[u8], vcp: u8, data_address: u8) -> Result<(u16, u16)> {
	// Some LG models echo the request's data address in the length byte.
	// Their checksum is nevertheless calculated with the real length 0x88.
	if reply.len() < 11 || reply[0] != 0x6e || (reply[1] != 0x88 && reply[1] != data_address) || reply[2] != 0x02 || reply[4] != vcp {
		bail!("invalid DDC reply for VCP 0x{vcp:02X}");
	}
	let checksum = reply[2..10].iter().fold(0x50 ^ 0x6e ^ 0x88, |checksum, byte| checksum ^ byte);
	if checksum != reply[10] {
		bail!("DDC reply checksum failed for VCP 0x{vcp:02X}");
	}
	if reply[3] != 0 {
		bail!("monitor does not support VCP 0x{vcp:02X} (status {})", reply[3]);
	}
	Ok((u16::from_be_bytes([reply[8], reply[9]]), u16::from_be_bytes([reply[6], reply[7]])))
}

fn brightness_percent(current: u16, maximum: u16) -> u8 {
	if maximum == 0 {
		return 0;
	}
	((u32::from(current).min(u32::from(maximum)) * 100 + u32::from(maximum) / 2) / u32::from(maximum)) as u8
}

fn brightness_value(percent: u8, maximum: u16) -> u16 {
	((u32::from(percent.min(100)) * u32::from(maximum) + 50) / 100) as u16
}

fn brightness_target(action: &BrightnessAction, current: u8) -> Result<u8> {
	if action.amount > 100 {
		bail!("brightness amount must be between 0 and 100");
	}
	Ok(match action.operation {
		BrightnessOperation::Increase => current.saturating_add(action.amount).min(100),
		BrightnessOperation::Decrease => current.saturating_sub(action.amount),
		BrightnessOperation::Set => action.amount,
	})
}

pub async fn set_input(target: InputTarget) -> Result<()> {
	if !(1..=255).contains(&target.value) {
		bail!("choose a monitor input code between 1 and 255");
	}
	blocking(move || {
		let (vcp, address) = match target.mode {
			InputMode::Standard => (VCP_INPUT_STANDARD, STANDARD_DATA_ADDRESS),
			InputMode::LgAlt => (VCP_INPUT_LG_ALT, LG_ALT_DATA_ADDRESS),
		};
		platform::with_monitor(&target.display_id, |monitor| monitor.write(vcp, target.value, address))?;
		log::info!("Native monitor input command sent: mode={:?}, code={}, display={}", target.mode, target.value, target.display_id);
		Ok(())
	})
	.await
}

pub async fn change_brightness(action: BrightnessAction) -> Result<BrightnessReading> {
	blocking(move || {
		let result = platform::with_monitor(&action.display_id, |monitor| {
			let (current, maximum) = if action.operation == BrightnessOperation::Set {
				// An absolute set must not wait on a read from the inactive input.
				// The common DDC brightness range is 0..100; the read-based
				// relative actions honor the monitor's actual maximum.
				(0, 100)
			} else {
				monitor.read(VCP_BRIGHTNESS, STANDARD_DATA_ADDRESS)?
			};
			if maximum == 0 {
				bail!("monitor reported a zero brightness range");
			}
			let percent = brightness_target(&action, brightness_percent(current, maximum))?;
			let value = brightness_value(percent, maximum);
			monitor.write(VCP_BRIGHTNESS, value, STANDARD_DATA_ADDRESS)?;
			Ok(BrightnessReading { percent, current: value, maximum })
		})?;
		log::info!("Native monitor brightness set: {}%, display={}", result.percent, action.display_id);
		Ok(result)
	})
	.await
}

#[tauri::command]
pub async fn set_monitor_input(target: InputTarget) -> Result<(), String> {
	set_input(target).await.map_err(|error| format!("{error:#}"))
}

#[tauri::command]
pub async fn set_monitor_brightness(display_id: String, percent: u8) -> Result<BrightnessReading, String> {
	change_brightness(BrightnessAction {
		display_id,
		operation: BrightnessOperation::Set,
		amount: percent,
	})
	.await
	.map_err(|error| format!("{error:#}"))
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
	tokio::task::spawn_blocking(move || {
		let _guard = DDC_LOCK.lock().map_err(|_| anyhow!("monitor control lock poisoned"))?;
		work()
	})
	.await
	.context("monitor control worker failed")?
}

#[tauri::command]
pub async fn list_monitors() -> Result<Vec<MonitorInfo>, String> {
	blocking(platform::list_monitors).await.map_err(|error| format!("{error:#}"))
}

#[tauri::command]
pub async fn get_monitor_brightness(display_id: String) -> Result<BrightnessReading, String> {
	blocking(move || {
		platform::with_monitor(&display_id, |monitor| {
			let (current, maximum) = monitor.read(VCP_BRIGHTNESS, STANDARD_DATA_ADDRESS)?;
			if maximum == 0 {
				bail!("monitor reported a zero brightness range");
			}
			Ok(BrightnessReading {
				percent: brightness_percent(current, maximum),
				current,
				maximum,
			})
		})
	})
	.await
	.map_err(|error| format!("{error:#}"))
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod platform {
	use super::*;
	use core_foundation::base::{CFType, TCFType};
	use core_foundation::data::CFData;
	use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
	use core_foundation::string::{CFString, CFStringRef};
	use core_foundation_sys::base::{CFAllocatorRef, CFRelease, CFTypeRef, kCFAllocatorDefault};
	use core_graphics::display::CGDisplay;
	use io_kit_sys::keys::kIOServicePlane;
	use io_kit_sys::types::{io_iterator_t, io_object_t};
	use io_kit_sys::{
		IOIteratorNext, IOObjectRelease, IORegistryEntryCreateCFProperty, IORegistryEntryGetParentEntry, IORegistryEntryGetPath, IOServiceGetMatchingServices, IOServiceMatching, kIOMasterPortDefault,
	};
	use libloading::Library;
	use std::ffi::{CStr, CString, c_void};
	use std::sync::OnceLock;
	use std::time::{Duration, Instant};

	type ServiceRef = CFTypeRef;
	type CreateService = unsafe extern "C" fn(CFAllocatorRef, io_object_t) -> ServiceRef;
	type WriteI2c = unsafe extern "C" fn(ServiceRef, u32, u32, *const c_void, u32) -> i32;
	type ReadI2c = unsafe extern "C" fn(ServiceRef, u32, u32, *mut c_void, u32) -> i32;
	type DisplayInfo = unsafe extern "C" fn(u32) -> CFDictionaryRef;

	struct Api {
		_library: Library,
		create: CreateService,
		write: WriteI2c,
		read: ReadI2c,
		display_info: DisplayInfo,
	}

	static API: OnceLock<Result<Api, String>> = OnceLock::new();

	fn api() -> Result<&'static Api> {
		API.get_or_init(|| {
			// SAFETY: The library and copied symbols remain alive in the static Api.
			unsafe {
				let library = Library::new("/System/Library/Frameworks/CoreDisplay.framework/CoreDisplay").map_err(|error| error.to_string())?;
				let create = *library.get::<CreateService>(b"IOAVServiceCreateWithService\0").map_err(|error| error.to_string())?;
				let write = *library.get::<WriteI2c>(b"IOAVServiceWriteI2C\0").map_err(|error| error.to_string())?;
				let read = *library.get::<ReadI2c>(b"IOAVServiceReadI2C\0").map_err(|error| error.to_string())?;
				let display_info = *library.get::<DisplayInfo>(b"CoreDisplay_DisplayCreateInfoDictionary\0").map_err(|error| error.to_string())?;
				Ok(Api {
					_library: library,
					create,
					write,
					read,
					display_info,
				})
			}
		})
		.as_ref()
		.map_err(|error| anyhow!("native DDC unavailable: {error}"))
	}

	struct IoObject(io_object_t);
	impl Drop for IoObject {
		fn drop(&mut self) {
			unsafe {
				IOObjectRelease(self.0);
			}
		}
	}

	struct AvService(ServiceRef);
	impl Drop for AvService {
		fn drop(&mut self) {
			unsafe {
				CFRelease(self.0);
			}
		}
	}

	pub struct Monitor {
		info: MonitorInfo,
		service: AvService,
		chip_address: u32,
	}

	fn format_i2c_error(action: &str, name: &str, status: i32) -> anyhow::Error {
		let code = status as u32;
		if code == 0xE011_4101 {
			anyhow!("{action} {name} timed out on the display I2C/DDC bus (IOReturn 0x{code:08X}); check the monitor's DDC/CI setting, replug the dock/adapter, or power-cycle the monitor")
		} else {
			anyhow!("{action} {name} failed: IOReturn 0x{code:08X}")
		}
	}

	impl Monitor {
		pub fn write(&self, vcp: u8, value: u16, data_address: u8) -> Result<()> {
			let packet = write_packet(vcp, value, data_address);
			let api = api()?;
			let started = Instant::now();
			// Apple Silicon's IOAVService transport needs a short pause before
			// sending. Send twice as m1ddc does: some displays ignore the first
			// acknowledged packet. A second write can fail after an input switch
			// has already moved the display away from this Mac. If the first
			// write itself fails (e.g. a 6s I2C timeout), fail immediately
			// instead of blocking a second time.
			let mut succeeded = false;
			let mut last_status = 0;
			for attempt in 0..2 {
				std::thread::sleep(Duration::from_millis(10));
				// SAFETY: The service is retained by this Monitor and packet is valid for this call.
				let status = unsafe { (api.write)(self.service.0, self.chip_address, u32::from(data_address), packet.as_ptr().cast(), packet.len() as u32) };
				if status == 0 {
					succeeded = true;
				} else {
					last_status = status;
					if attempt == 0 && last_status as u32 == 0xE011_4101 {
						break;
					}
					if attempt == 1 && succeeded {
						log::debug!("second DDC write to {} failed after first was accepted: IOReturn 0x{:08X}", self.info.id, status as u32);
					}
				}
			}
			if !succeeded {
				return Err(format_i2c_error("DDC write to", &self.info.name, last_status));
			}
			log::debug!(
				"DDC write to {}: VCP=0x{:02X}, value={}, address=0x{:02X}, elapsed_ms={}",
				self.info.id,
				vcp,
				value,
				data_address,
				started.elapsed().as_millis()
			);
			Ok(())
		}

		pub fn read(&self, vcp: u8, data_address: u8) -> Result<(u16, u16)> {
			let packet = read_packet(vcp, data_address);
			let api = api()?;
			let mut last_error = None;
			// Match m1ddc's DDC_READ_ATTEMPTS = 4: LG displays occasionally return
			// an empty or echoed reply on the first read attempt.
			for _ in 0..4 {
				std::thread::sleep(Duration::from_millis(10));
				// SAFETY: The service is retained by this Monitor and packet is valid for this call.
				let status = unsafe { (api.write)(self.service.0, self.chip_address, u32::from(data_address), packet.as_ptr().cast(), packet.len() as u32) };
				if status != 0 {
					return Err(format_i2c_error("DDC read request to", &self.info.name, status));
				}
				std::thread::sleep(Duration::from_millis(50));
				let mut reply = [0u8; 12];
				// SAFETY: The service is retained by this Monitor and reply is valid for this call.
				let status = unsafe { (api.read)(self.service.0, self.chip_address, u32::from(data_address), reply.as_mut_ptr().cast(), reply.len() as u32) };
				if status != 0 {
					return Err(format_i2c_error("DDC read from", &self.info.name, status));
				}
				match parse_vcp_reply(&reply, vcp, data_address) {
					Ok(values) => return Ok(values),
					Err(error) => {
						// If the monitor explicitly reported unsupported, don't retry.
						if reply.len() >= 5 && reply[0] == 0x6e && reply[2] == 0x02 && reply[3] == 1 && reply[4] == vcp {
							return Err(error);
						}
						last_error = Some(error);
						std::thread::sleep(Duration::from_millis(50));
					}
				}
			}
			Err(last_error.unwrap_or_else(|| anyhow!("DDC read from {} returned no valid reply", self.info.name)))
		}
	}

	fn property(object: io_object_t, key: &str) -> Option<CFType> {
		let key = CFString::new(key);
		// SAFETY: IOKit returns a retained CF object or null.
		let raw = unsafe { IORegistryEntryCreateCFProperty(object, key.as_concrete_TypeRef(), kCFAllocatorDefault, 0) };
		if raw.is_null() { None } else { Some(unsafe { CFType::wrap_under_create_rule(raw) }) }
	}

	fn is_external(proxy: io_object_t) -> bool {
		property(proxy, "Location")
			.and_then(|value| value.downcast::<CFString>())
			.is_some_and(|value| value.to_string() == "External")
	}

	fn chip_address(proxy: io_object_t) -> u32 {
		let mut parent = 0;
		// SAFETY: The returned parent is owned by this function and released below.
		if unsafe { IORegistryEntryGetParentEntry(proxy, kIOServicePlane, &mut parent) } != 0 {
			return 0x37;
		}
		let parent = IoObject(parent);
		if property(parent.0, "EPICProviderClass")
			.and_then(|value| value.downcast::<CFString>())
			.is_some_and(|value| value.to_string() == "AppleDCPMCDP29XX")
		{
			0xB7
		} else {
			0x37
		}
	}

	fn registry_path(object: io_object_t) -> Result<String> {
		let mut buffer = [0i8; 1024];
		// SAFETY: IOKit writes a NUL-terminated registry path into this buffer.
		let status = unsafe { IORegistryEntryGetPath(object, kIOServicePlane, buffer.as_mut_ptr()) };
		if status != 0 {
			bail!("could not read display port path: IOReturn 0x{:08X}", status as u32);
		}
		Ok(unsafe { CStr::from_ptr(buffer.as_ptr()) }.to_string_lossy().into_owned())
	}

	fn display_details(service_path: &str) -> Option<MonitorInfo> {
		let api = api().ok()?;
		for display_id in CGDisplay::active_displays().ok()? {
			// SAFETY: CoreDisplay returns a retained dictionary or null.
			let raw = unsafe { (api.display_info)(display_id) };
			if raw.is_null() {
				continue;
			}
			let info: CFDictionary<CFString, CFType> = unsafe { CFDictionary::wrap_under_create_rule(raw) };
			let Some(location) = info.find(CFString::new("IODisplayLocation")).and_then(|value| value.downcast::<CFString>()) else {
				continue;
			};
			let location = location.to_string();
			let Some(port) = location
				.split('/')
				.find_map(|part| part.strip_prefix("dispext").map(|suffix| format!("dispext{}", suffix.split('@').next().unwrap_or_default())))
			else {
				continue;
			};
			if !service_path.contains(&format!("/{port}:")) {
				continue;
			}
			if let Some(data) = info.find(CFString::new("IODisplayEDIDOriginal")).and_then(|value| value.downcast::<CFData>()) {
				let bytes = data.bytes();
				if bytes.len() >= 128 {
					let mut edid = [0u8; 128];
					edid.copy_from_slice(&bytes[..128]);
					if let Ok(details) = monitor_info(&edid, service_path) {
						return Some(details);
					}
				}
			}
			let name = info
				.find(CFString::new("DisplayProductName"))
				.and_then(|value| value.downcast::<CFDictionary>())
				.and_then(|names| names.get_keys_and_values().1.first().copied())
				.map(|raw| unsafe { CFString::wrap_under_get_rule(raw as CFStringRef) }.to_string())
				.unwrap_or_else(|| "External monitor".to_owned());
			let serial = CGDisplay::new(display_id).serial_number().to_string();
			return Some(MonitorInfo {
				id: service_path.to_owned(),
				name,
				serial,
			});
		}
		None
	}

	fn enumerate() -> Result<Vec<Monitor>> {
		let api = api()?;
		let name = CString::new("DCPAVServiceProxy").unwrap();
		// SAFETY: IOServiceMatching returns a dictionary consumed by GetMatchingServices.
		let matching = unsafe { IOServiceMatching(name.as_ptr()) };
		if matching.is_null() {
			bail!("could not create DDC service query");
		}
		let mut iterator: io_iterator_t = 0;
		// SAFETY: IOKit owns the matching dictionary after this call.
		let status = unsafe { IOServiceGetMatchingServices(kIOMasterPortDefault, matching, &mut iterator) };
		if status != 0 {
			bail!("DDC service query failed: IOReturn 0x{:08X}", status as u32);
		}
		let iterator = IoObject(iterator);
		let mut monitors = Vec::new();
		loop {
			// SAFETY: the iterator is retained for the duration of the loop.
			let proxy = unsafe { IOIteratorNext(iterator.0) };
			if proxy == 0 {
				break;
			}
			let proxy = IoObject(proxy);
			if !is_external(proxy.0) {
				continue;
			}
			let path = registry_path(proxy.0)?;
			// SAFETY: a successful IOAVServiceCreateWithService returns a retained CF object.
			let service = unsafe { (api.create)(kCFAllocatorDefault, proxy.0) };
			if service.is_null() {
				log::warn!("Could not open DDC service at {path}");
				continue;
			}
			let service = AvService(service);
			let info = display_details(&path).unwrap_or_else(|| MonitorInfo {
				id: path.clone(),
				name: "External monitor".to_owned(),
				serial: path.split('/').find(|part| part.contains("dcpav-service-epic")).unwrap_or("unknown port").to_owned(),
			});
			monitors.push(Monitor {
				info,
				service,
				chip_address: chip_address(proxy.0),
			});
		}
		Ok(monitors)
	}

	pub fn list_monitors() -> Result<Vec<MonitorInfo>> {
		Ok(enumerate()?.into_iter().map(|monitor| monitor.info).collect())
	}

	#[cfg(test)]
	pub fn diagnostic_read_brightness_at_chip(chip_address: u32) -> Result<(u16, u16)> {
		let mut monitors = enumerate()?;
		if monitors.len() != 1 {
			bail!("expected exactly one external monitor for chip-address probe");
		}
		monitors[0].chip_address = chip_address;
		monitors[0].read(VCP_BRIGHTNESS, STANDARD_DATA_ADDRESS)
	}

	pub fn with_monitor<T>(id: &str, operation: impl FnOnce(&Monitor) -> Result<T>) -> Result<T> {
		let mut monitors = enumerate()?;
		if monitors.is_empty() {
			bail!("no DDC-capable external monitor found; check its connection and DDC/CI setting");
		}
		let monitor = if id.is_empty() {
			if monitors.len() != 1 {
				bail!("choose a monitor in the key settings; {} external monitors are available", monitors.len());
			}
			monitors.pop().unwrap()
		} else {
			let matches = monitors.into_iter().filter(|monitor| monitor.info.id == id).collect::<Vec<_>>();
			if matches.len() != 1 {
				bail!("monitor {id} was not found or is ambiguous; select a connected monitor again");
			}
			matches.into_iter().next().unwrap()
		};
		operation(&monitor)
	}
}

#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
mod platform {
	use super::*;
	pub struct Monitor;
	impl Monitor {
		pub fn write(&self, _vcp: u8, _value: u16, _data_address: u8) -> Result<()> {
			bail!("native DDC control requires Apple Silicon macOS")
		}
		pub fn read(&self, _vcp: u8, _data_address: u8) -> Result<(u16, u16)> {
			bail!("native DDC control requires Apple Silicon macOS")
		}
	}
	pub fn list_monitors() -> Result<Vec<MonitorInfo>> {
		bail!("native DDC control requires Apple Silicon macOS")
	}
	pub fn with_monitor<T>(_id: &str, _operation: impl FnOnce(&Monitor) -> Result<T>) -> Result<T> {
		bail!("native DDC control requires Apple Silicon macOS")
	}
}

fn valid_edid(edid: &[u8; 128]) -> bool {
	edid.starts_with(&[0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0]) && edid.iter().fold(0u8, |sum, byte| sum.wrapping_add(*byte)) == 0
}

fn descriptor(edid: &[u8; 128], tag: u8) -> Option<String> {
	(54..=108).step_by(18).find_map(|offset| {
		if edid[offset..offset + 4] != [0, 0, 0, tag] {
			return None;
		}
		let value = &edid[offset + 5..offset + 18];
		let end = value.iter().position(|byte| *byte == b'\n' || *byte == 0).unwrap_or(value.len());
		let text = String::from_utf8_lossy(&value[..end]).trim().to_owned();
		(!text.is_empty()).then_some(text)
	})
}

fn monitor_info(edid: &[u8; 128], id: &str) -> Result<MonitorInfo> {
	if !valid_edid(edid) {
		bail!("invalid monitor EDID");
	}
	let vendor = u16::from_be_bytes([edid[8], edid[9]]);
	let model = u16::from_le_bytes([edid[10], edid[11]]);
	let serial = u32::from_le_bytes([edid[12], edid[13], edid[14], edid[15]]);
	let serial_text = descriptor(edid, 0xff).unwrap_or_default();
	let name = descriptor(edid, 0xfc).unwrap_or_else(|| format!("Monitor {vendor:04X}:{model:04X}"));
	Ok(MonitorInfo {
		id: id.to_owned(),
		name,
		serial: if serial_text.is_empty() { serial.to_string() } else { serial_text },
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn lg_alt_input_uses_f4_and_50_in_checksum() {
		let alt = write_packet(VCP_INPUT_LG_ALT, 145, LG_ALT_DATA_ADDRESS);
		assert_eq!(&alt[..5], &[0x84, 0x03, 0xf4, 0, 0x91]);
		assert_eq!(alt.iter().fold(0x6e ^ 0x50, |sum, byte| sum ^ byte), 0);
		let standard = write_packet(VCP_INPUT_STANDARD, 18, STANDARD_DATA_ADDRESS);
		assert_eq!(&standard[..5], &[0x84, 0x03, 0x60, 0, 18]);
		assert_ne!(alt[5], standard[5]);
	}

	#[test]
	fn brightness_reads_and_clamps_percentages() {
		let mut reply = [0x6e, 0x88, 0x02, 0, 0x10, 0, 0, 100, 0, 41, 0];
		reply[10] = reply[..10].iter().fold(0x50, |sum, byte| sum ^ byte);
		assert_eq!(parse_vcp_reply(&reply, 0x10, 0x51).unwrap(), (41, 100));
		reply[1] = 0x51;
		assert_eq!(parse_vcp_reply(&reply, 0x10, 0x51).unwrap(), (41, 100), "LG's echoed address is accepted");
		reply[1] = 0x88;
		assert_eq!(brightness_percent(41, 100), 41);
		assert_eq!(brightness_value(75, 200), 150);
		let action = BrightnessAction {
			display_id: String::new(),
			operation: BrightnessOperation::Increase,
			amount: 10,
		};
		assert_eq!(brightness_target(&action, 95).unwrap(), 100);
		let action = BrightnessAction {
			operation: BrightnessOperation::Decrease,
			..action
		};
		assert_eq!(brightness_target(&action, 5).unwrap(), 0);
		reply[10] ^= 1;
		assert!(parse_vcp_reply(&reply, 0x10, 0x51).is_err());
	}

	#[test]
	fn edid_identity_is_stable_and_checked() {
		let mut edid = [0u8; 128];
		edid[..8].copy_from_slice(&[0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0]);
		edid[8..10].copy_from_slice(&0x1e6du16.to_be_bytes());
		edid[10..12].copy_from_slice(&0x7765u16.to_le_bytes());
		edid[12..16].copy_from_slice(&96424u32.to_le_bytes());
		edid[54..59].copy_from_slice(&[0, 0, 0, 0xfc, 0]);
		edid[59..72].copy_from_slice(b"LG ULTRAGEAR\n");
		edid[127] = (0u8).wrapping_sub(edid[..127].iter().fold(0u8, |sum, byte| sum.wrapping_add(*byte)));
		let info = monitor_info(&edid, "port-1").unwrap();
		assert_eq!(info.name, "LG ULTRAGEAR");
		assert_eq!(info.id, "port-1");
		edid[127] ^= 1;
		assert!(monitor_info(&edid, "port-1").is_err());
	}

	#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
	#[test]
	#[ignore = "read-only hardware probe; run explicitly on a connected DDC monitor"]
	fn connected_monitor_can_be_enumerated_without_a_ddc_read() {
		let monitors = platform::list_monitors().unwrap();
		println!("Detected monitors: {monitors:?}");
		assert!(!monitors.is_empty(), "expected an external DDC monitor");
	}

	#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
	#[test]
	#[ignore = "read-only hardware probe; brightness requires an active DDC bus"]
	fn connected_monitor_can_report_brightness() {
		let monitors = platform::list_monitors().unwrap();
		assert!(!monitors.is_empty(), "expected an external DDC monitor");
		let (current, maximum) = platform::with_monitor(&monitors[0].id, |monitor| monitor.read(VCP_BRIGHTNESS, STANDARD_DATA_ADDRESS)).unwrap();
		assert!(maximum > 0 && current <= maximum);
	}

	#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
	#[tokio::test]
	#[ignore = "sends a real monitor input command; set OPENDECK_TEST_MONITOR_INPUT_VALUE to opt in"]
	async fn connected_monitor_can_receive_input_command() {
		let value: u16 = std::env::var("OPENDECK_TEST_MONITOR_INPUT_VALUE")
			.expect("set OPENDECK_TEST_MONITOR_INPUT_VALUE to the desired monitor input code")
			.parse()
			.expect("input code must be an integer");
		let mode = match std::env::var("OPENDECK_TEST_MONITOR_INPUT_MODE").as_deref() {
			Ok("standard") => InputMode::Standard,
			Ok("lgAlt") => InputMode::LgAlt,
			_ => panic!("set OPENDECK_TEST_MONITOR_INPUT_MODE to standard or lgAlt"),
		};
		let display_id = std::env::var("OPENDECK_TEST_MONITOR_DISPLAY_ID").unwrap_or_default();
		set_input(InputTarget { display_id, mode, value }).await.unwrap();
	}

	#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
	#[test]
	#[ignore = "read-only diagnostic for HDMI bridge chip addresses"]
	fn hdmi_bridge_chip_addresses_can_be_probed_without_changing_monitor() {
		let mut responded = false;
		for address in [0x37, 0xB7] {
			let result = platform::diagnostic_read_brightness_at_chip(address);
			responded |= result.is_ok();
			println!("chip address 0x{address:02X}: {result:?}");
		}
		assert!(responded, "neither DDC chip address returned a brightness reading");
	}
}
