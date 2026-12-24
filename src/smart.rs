//! Read-only disk health from Windows storage IOCTLs.

use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    NVMeDataTypeLogPage, PropertyStandardQuery, ProtocolTypeNvme, StorageDeviceProperty,
    StorageDeviceProtocolSpecificProperty, StorageDeviceTemperatureProperty, IOCTL_STORAGE_PREDICT_FAILURE,
    IOCTL_STORAGE_QUERY_PROPERTY, STORAGE_DEVICE_DESCRIPTOR, STORAGE_PREDICT_FAILURE, STORAGE_PROPERTY_QUERY,
    STORAGE_PROTOCOL_SPECIFIC_DATA, STORAGE_TEMPERATURE_DATA_DESCRIPTOR,
};

use crate::winutil::wide;

const NVME_HEALTH_LOG: u32 = 0x02;
const NVME_HEALTH_LEN: u32 = 512;

#[derive(Clone, Debug)]
pub struct DiskHealth {
    pub letter: char,
    pub name: String,
    pub predict_failure: Option<bool>,
    pub detail: String,
}

#[repr(C)]
struct ProtocolQuery {
    property_id: i32,
    query_type: i32,
    protocol: STORAGE_PROTOCOL_SPECIFIC_DATA,
}

struct NvmeHealth {
    critical_warning: u8,
    celsius: Option<i16>,
    spare: u8,
    spare_threshold: u8,
    used: u8,
}

pub fn health(letter: char) -> DiskHealth {
    let Some(handle) = open_drive(letter) else {
        return DiskHealth {
            letter,
            name: format!("{letter}:"),
            predict_failure: None,
            detail: "Windows did not open this drive for a health check.".into(),
        };
    };
    let name = device_name(handle).unwrap_or_else(|| format!("{letter}:"));
    let nvme = nvme_health(handle);
    let predict = predict_failure(handle);
    let temp = temperature(handle).or_else(|| nvme.as_ref().and_then(|n| n.celsius));
    unsafe { CloseHandle(handle) };

    let predict_failure = match (&nvme, predict) {
        (Some(n), _) if n.critical_warning != 0 || n.spare < n.spare_threshold => Some(true),
        (Some(_), _) => Some(false),
        (None, other) => other,
    };
    DiskHealth {
        letter,
        name,
        predict_failure,
        detail: detail_text(predict_failure, temp, nvme.as_ref()),
    }
}

fn detail_text(predict_failure: Option<bool>, temp: Option<i16>, nvme: Option<&NvmeHealth>) -> String {
    let mut parts = Vec::new();
    match predict_failure {
        Some(true) => parts.push("This disk may fail. Back up important files".into()),
        Some(false) => parts.push("Healthy".into()),
        None => parts.push("This drive did not return a failure prediction".into()),
    }
    if let Some(temp) = temp {
        parts.push(format!("{temp}°C"));
    }
    if let Some(nvme) = nvme {
        parts.push(format!("{}% of rated writes used", nvme.used));
        parts.push(format!("{}% spare left", nvme.spare));
    }
    parts.join(" · ")
}

fn open_drive(letter: char) -> Option<HANDLE> {
    let path = wide(format!(r"\\.\{}:", letter.to_ascii_uppercase()));
    // Access 0 lets a normal user query the volume. GENERIC_READ needs administrator rights.
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null(),
            OPEN_EXISTING,
            0,
            null_mut(),
        )
    };
    (handle != INVALID_HANDLE_VALUE && !handle.is_null()).then_some(handle)
}

fn query_property(handle: HANDLE, property: i32, buf: &mut [u8]) -> Option<u32> {
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: property,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            &query as *const _ as *const _,
            std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            buf.as_mut_ptr() as *mut _,
            buf.len() as u32,
            &mut returned,
            null_mut(),
        )
    };
    (ok != 0).then_some(returned)
}

fn device_name(handle: HANDLE) -> Option<String> {
    let mut buf = [0u8; 1024];
    let returned = query_property(handle, StorageDeviceProperty, &mut buf)?;
    if returned < std::mem::size_of::<STORAGE_DEVICE_DESCRIPTOR>() as u32 {
        return None;
    }
    let desc = unsafe { &*(buf.as_ptr() as *const STORAGE_DEVICE_DESCRIPTOR) };
    let vendor = c_string(&buf, desc.VendorIdOffset);
    let product = c_string(&buf, desc.ProductIdOffset);
    let name = format!("{vendor} {product}").trim().to_string();
    (!name.is_empty()).then_some(name)
}

fn temperature(handle: HANDLE) -> Option<i16> {
    let mut buf = [0u8; 256];
    let returned = query_property(handle, StorageDeviceTemperatureProperty, &mut buf)?;
    if returned < std::mem::size_of::<STORAGE_TEMPERATURE_DATA_DESCRIPTOR>() as u32 {
        return None;
    }
    let desc = unsafe { &*(buf.as_ptr() as *const STORAGE_TEMPERATURE_DATA_DESCRIPTOR) };
    if desc.InfoCount == 0 {
        return None;
    }
    let temp = desc.TemperatureInfo[0].Temperature;
    (temp > -40 && temp < 150).then_some(temp)
}

fn nvme_health(handle: HANDLE) -> Option<NvmeHealth> {
    let query = ProtocolQuery {
        property_id: StorageDeviceProtocolSpecificProperty,
        query_type: PropertyStandardQuery,
        protocol: STORAGE_PROTOCOL_SPECIFIC_DATA {
            ProtocolType: ProtocolTypeNvme,
            DataType: NVMeDataTypeLogPage as u32,
            ProtocolDataRequestValue: NVME_HEALTH_LOG,
            ProtocolDataRequestSubValue: 0,
            ProtocolDataOffset: std::mem::size_of::<STORAGE_PROTOCOL_SPECIFIC_DATA>() as u32,
            ProtocolDataLength: NVME_HEALTH_LEN,
            FixedProtocolReturnData: 0,
            ProtocolDataRequestSubValue2: 0,
            ProtocolDataRequestSubValue3: 0,
            ProtocolDataRequestSubValue4: 0,
        },
    };
    let mut buf = [0u8; 8 + 40 + 512];
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            &query as *const _ as *const _,
            std::mem::size_of::<ProtocolQuery>() as u32,
            buf.as_mut_ptr() as *mut _,
            buf.len() as u32,
            &mut returned,
            null_mut(),
        )
    };
    if ok == 0 || returned < 48 + 6 {
        return None;
    }
    let proto_off = u32::from_le_bytes(buf[24..28].try_into().ok()?) as usize;
    let data_off = 8 + proto_off;
    if data_off + 6 > buf.len() {
        return None;
    }
    let kelvin = u16::from_le_bytes([buf[data_off + 1], buf[data_off + 2]]);
    let celsius = (kelvin > 0).then_some(kelvin as i16 - 273);
    Some(NvmeHealth {
        critical_warning: buf[data_off],
        celsius,
        spare: buf[data_off + 3],
        spare_threshold: buf[data_off + 4],
        used: buf[data_off + 5],
    })
}

fn predict_failure(handle: HANDLE) -> Option<bool> {
    let mut info = STORAGE_PREDICT_FAILURE { PredictFailure: 0, VendorSpecific: [0; 512] };
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_PREDICT_FAILURE,
            null(),
            0,
            &mut info as *mut _ as *mut _,
            std::mem::size_of::<STORAGE_PREDICT_FAILURE>() as u32,
            &mut returned,
            null_mut(),
        )
    };
    (ok != 0).then_some(info.PredictFailure != 0)
}

fn c_string(buf: &[u8], offset: u32) -> String {
    if offset == 0 || offset as usize >= buf.len() {
        return String::new();
    }
    let bytes = &buf[offset as usize..];
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_check_returns_a_drive_letter() {
        let report = health('C');
        assert_eq!(report.letter, 'C');
        assert!(!report.detail.is_empty());
        assert!(!report.name.is_empty());
    }

    #[test]
    fn health_check_reads_this_pc_without_admin() {
        let report = health('C');
        assert_ne!(report.detail, "Windows did not open this drive for a health check.");
        assert!(report.name != "C:" || report.predict_failure.is_some() || report.detail.contains("°C"));
    }
}
