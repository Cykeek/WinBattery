//! Minimal raw WMI helper.
//!
//! The `wmi` crate cannot pass embedded objects or byte arrays as method
//! inputs, and HP's BIOS interface needs both. This module talks to
//! `IWbemServices` directly and keeps the unsafe surface in one place.

use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::time::{Duration, Instant};

use thiserror::Error;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
    CoSetProxyBlanket, CoUninitialize, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL,
    RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::System::Ole::{
    SafeArrayCreateVector, SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound,
    SafeArrayPutElement,
};
use windows::Win32::System::Variant::{
    VARENUM, VARIANT, VT_ARRAY, VT_BOOL, VT_BSTR, VT_EMPTY, VT_I4, VT_NULL, VT_UI1, VT_UI4,
    VT_UNKNOWN, VariantClear,
};
use windows::Win32::System::Wmi::{
    IEnumWbemClassObject, IWbemClassObject, IWbemContext, IWbemLocator, IWbemServices,
    WBEM_FLAG_CONNECT_USE_MAX_WAIT, WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY,
    WBEM_S_TIMEDOUT, WbemLocator,
};
use windows::core::{BSTR, IUnknown, Interface, PCWSTR};

const RPC_E_CHANGED_MODE: i32 = 0x8001_0106u32 as i32;
const RPC_C_AUTHN_WINNT: u32 = 10;
const RPC_C_AUTHZ_NONE: u32 = 0;

#[derive(Debug, Error)]
pub enum WmiError {
    #[error("COM initialization failed: {0}")]
    Com(windows::core::Error),
    #[error("WMI call failed: {0}")]
    Windows(#[from] windows::core::Error),
    #[error("WMI returned no object")]
    Empty,
    #[error("WMI property '{0}' is missing or null")]
    MissingProperty(String),
    #[error("WMI property '{0}' has unexpected type {1:?}")]
    UnexpectedType(String, VARENUM),
    #[error("WMI method returned no output parameters")]
    NoOutput,
    #[error("WMI operation exceeded its bounded wait or result limit")]
    Limit,
}

struct ComGuard {
    initialized: bool,
}

impl ComGuard {
    fn new() -> Result<Self, WmiError> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() {
            Ok(Self { initialized: true })
        } else if hr.0 == RPC_E_CHANGED_MODE {
            // Another apartment already owns this thread; use it as-is.
            Ok(Self { initialized: false })
        } else {
            Err(WmiError::Com(windows::core::Error::from_hresult(hr)))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.initialized {
            unsafe { CoUninitialize() };
        }
    }
}

pub struct WmiConnection {
    services: IWbemServices,
    _com: ComGuard,
}

pub struct WmiObject {
    inner: IWbemClassObject,
}

impl WmiConnection {
    pub fn connect(namespace: &str) -> Result<Self, WmiError> {
        let com = ComGuard::new()?;
        let locator: IWbemLocator =
            unsafe { CoCreateInstance(&WbemLocator, None::<&IUnknown>, CLSCTX_INPROC_SERVER)? };

        let services = unsafe {
            locator.ConnectServer(
                &BSTR::from(namespace),
                &BSTR::default(),
                &BSTR::default(),
                &BSTR::default(),
                WBEM_FLAG_CONNECT_USE_MAX_WAIT.0,
                &BSTR::default(),
                None::<&IWbemContext>,
            )?
        };

        unsafe {
            CoSetProxyBlanket(
                &services,
                RPC_C_AUTHN_WINNT,
                RPC_C_AUTHZ_NONE,
                PCWSTR::null(),
                RPC_C_AUTHN_LEVEL_CALL,
                RPC_C_IMP_LEVEL_IMPERSONATE,
                None,
                EOAC_NONE,
            )?;
        }

        Ok(Self {
            services,
            _com: com,
        })
    }

    pub fn get_object(&self, path: &str) -> Result<WmiObject, WmiError> {
        let mut object = None;
        let mut call = None;
        unsafe {
            self.services.GetObject(
                &BSTR::from(path),
                WBEM_FLAG_RETURN_IMMEDIATELY,
                None::<&IWbemContext>,
                Some(&mut object),
                Some(&mut call),
            )?;
        }
        let object = if let Some(call) = call {
            unsafe { call.GetResultObject(3_000)? }
        } else {
            object.ok_or(WmiError::Empty)?
        };
        Ok(WmiObject::new(object))
    }

    pub fn query(&self, wql: &str) -> Result<Vec<WmiObject>, WmiError> {
        let enumerator = self.query_enumerator(wql)?;
        Self::collect_until(enumerator, Instant::now() + Duration::from_secs(3))
    }

    pub fn query_until(&self, wql: &str, deadline: Instant) -> Result<Vec<WmiObject>, WmiError> {
        query_remaining_ms(deadline, Instant::now())?;
        let enumerator = self.query_enumerator(wql);
        query_remaining_ms(deadline, Instant::now())?;
        Self::collect_until(enumerator?, deadline)
    }

    fn query_enumerator(&self, wql: &str) -> Result<IEnumWbemClassObject, WmiError> {
        Ok(unsafe {
            self.services.ExecQuery(
                &BSTR::from("WQL"),
                &BSTR::from(wql),
                WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                None::<&IWbemContext>,
            )?
        })
    }

    fn collect_until(
        enumerator: IEnumWbemClassObject,
        deadline: Instant,
    ) -> Result<Vec<WmiObject>, WmiError> {
        let mut result = Vec::new();
        loop {
            if result.len() >= 2048 {
                return Err(WmiError::Limit);
            }
            let mut objects = [None];
            let mut returned = 0u32;
            let remaining = query_remaining_ms(deadline, Instant::now())?;
            let status = unsafe { enumerator.Next(remaining, &mut objects, &mut returned) };
            query_remaining_ms(deadline, Instant::now())?;
            status.ok()?;
            if status.0 == WBEM_S_TIMEDOUT.0 {
                return Err(WmiError::Limit);
            }
            if returned == 0 {
                break;
            }
            if let Some(object) = objects[0].take() {
                result.push(WmiObject::new(object));
            }
        }
        Ok(result)
    }

    pub fn exec_method(
        &self,
        class: &str,
        method: &str,
        in_params: &WmiObject,
    ) -> Result<WmiObject, WmiError> {
        let mut out = None;
        let mut call = None;
        unsafe {
            self.services.ExecMethod(
                &BSTR::from(class),
                &BSTR::from(method),
                WBEM_FLAG_RETURN_IMMEDIATELY,
                None::<&IWbemContext>,
                &in_params.inner,
                Some(&mut out),
                Some(&mut call),
            )?;
        }
        let out = if let Some(call) = call {
            unsafe { call.GetResultObject(3_000)? }
        } else {
            out.ok_or(WmiError::NoOutput)?
        };
        Ok(WmiObject::new(out))
    }
}

fn query_remaining_ms(deadline: Instant, now: Instant) -> Result<i32, WmiError> {
    let remaining = deadline.saturating_duration_since(now).as_millis();
    if remaining == 0 {
        Err(WmiError::Limit)
    } else {
        Ok(remaining.min(i32::MAX as u128) as i32)
    }
}

impl WmiObject {
    fn new(inner: IWbemClassObject) -> Self {
        Self { inner }
    }

    fn variant(&self, name: &str) -> Result<VARIANT, WmiError> {
        let mut value = VARIANT::default();
        unsafe {
            self.inner
                .Get(&BSTR::from(name), 0, &mut value, None, None)?;
        }
        Ok(value)
    }

    pub fn get_string(&self, name: &str) -> Result<String, WmiError> {
        let mut value = self.variant(name)?;
        let result = unsafe {
            let inner = &*value.Anonymous.Anonymous;
            match inner.vt {
                vt if vt == VT_BSTR => Ok(inner.Anonymous.bstrVal.to_string()),
                vt if vt == VT_NULL || vt == VT_EMPTY => Ok(String::new()),
                vt => Err(WmiError::UnexpectedType(name.to_string(), vt)),
            }
        };
        unsafe {
            let _ = VariantClear(&mut value);
        }
        result
    }

    pub fn get_u32(&self, name: &str) -> Result<u32, WmiError> {
        let mut value = self.variant(name)?;
        let result = unsafe {
            let inner = &*value.Anonymous.Anonymous;
            match inner.vt {
                vt if vt == VT_UI4 => Ok(inner.Anonymous.ulVal),
                vt if vt == VT_I4 => Ok(inner.Anonymous.lVal as u32),
                vt => Err(WmiError::UnexpectedType(name.to_string(), vt)),
            }
        };
        unsafe {
            let _ = VariantClear(&mut value);
        }
        result
    }

    pub fn get_bool(&self, name: &str) -> Result<bool, WmiError> {
        let mut value = self.variant(name)?;
        let result = unsafe {
            let inner = &*value.Anonymous.Anonymous;
            match inner.vt {
                vt if vt == VT_BOOL => Ok(inner.Anonymous.boolVal.0 != 0),
                vt if vt == VT_I4 => Ok(inner.Anonymous.lVal != 0),
                vt if vt == VT_UI4 => Ok(inner.Anonymous.ulVal != 0),
                vt if vt == VT_NULL || vt == VT_EMPTY => {
                    Err(WmiError::MissingProperty(name.to_string()))
                }
                vt => Err(WmiError::UnexpectedType(name.to_string(), vt)),
            }
        };
        unsafe {
            let _ = VariantClear(&mut value);
        }
        result
    }

    pub fn get_u8_array(&self, name: &str) -> Result<Vec<u8>, WmiError> {
        let mut value = self.variant(name)?;
        let result = (|| unsafe {
            let inner = &*value.Anonymous.Anonymous;
            if inner.vt != (VT_ARRAY | VT_UI1) {
                Err(WmiError::UnexpectedType(name.to_string(), inner.vt))
            } else {
                let array = inner.Anonymous.parray;
                if array.is_null() {
                    Err(WmiError::MissingProperty(name.to_string()))
                } else {
                    let lower = SafeArrayGetLBound(array, 1)?;
                    let upper = SafeArrayGetUBound(array, 1)?;
                    let mut bytes = Vec::with_capacity(array_length(lower, upper)?);
                    for index in lower..=upper {
                        let mut byte = 0u8;
                        SafeArrayGetElement(array, &index, &mut byte as *mut u8 as *mut c_void)?;
                        bytes.push(byte);
                    }
                    Ok(bytes)
                }
            }
        })();
        unsafe {
            let _ = VariantClear(&mut value);
        }
        result
    }

    pub fn get_string_array(&self, name: &str) -> Result<Vec<String>, WmiError> {
        let mut value = self.variant(name)?;
        let result = (|| unsafe {
            let inner = &*value.Anonymous.Anonymous;
            if inner.vt != (VT_ARRAY | VT_BSTR) {
                Err(WmiError::UnexpectedType(name.to_string(), inner.vt))
            } else {
                let array = inner.Anonymous.parray;
                if array.is_null() {
                    Err(WmiError::MissingProperty(name.to_string()))
                } else {
                    let lower = SafeArrayGetLBound(array, 1)?;
                    let upper = SafeArrayGetUBound(array, 1)?;
                    let mut strings = Vec::with_capacity(array_length(lower, upper)?);
                    for index in lower..=upper {
                        let mut bstr = BSTR::default();
                        SafeArrayGetElement(array, &index, &mut bstr as *mut BSTR as *mut c_void)?;
                        strings.push(bstr.to_string());
                    }
                    Ok(strings)
                }
            }
        })();
        unsafe {
            let _ = VariantClear(&mut value);
        }
        result
    }

    pub fn get_object(&self, name: &str) -> Result<WmiObject, WmiError> {
        let mut value = self.variant(name)?;
        let result = unsafe {
            let inner = &*value.Anonymous.Anonymous;
            match inner.vt {
                vt if vt == VT_UNKNOWN => {
                    let unknown = (*inner.Anonymous.punkVal).clone();
                    unknown
                        .ok_or_else(|| WmiError::MissingProperty(name.to_string()))
                        .and_then(|u| u.cast::<IWbemClassObject>().map_err(WmiError::from))
                        .map(WmiObject::new)
                }
                vt if vt == VT_NULL || vt == VT_EMPTY => {
                    Err(WmiError::MissingProperty(name.to_string()))
                }
                vt => Err(WmiError::UnexpectedType(name.to_string(), vt)),
            }
        };
        unsafe {
            let _ = VariantClear(&mut value);
        }
        result
    }

    pub fn variant_type(&self, name: &str) -> Result<i32, WmiError> {
        let mut value = self.variant(name)?;
        let vt = unsafe { (*value.Anonymous.Anonymous).vt.0 as i32 };
        unsafe {
            let _ = VariantClear(&mut value);
        }
        Ok(vt)
    }

    pub fn put_u32(&self, name: &str, value: u32) -> Result<(), WmiError> {
        let mut variant = VARIANT::default();
        unsafe {
            let inner = &mut *variant.Anonymous.Anonymous;
            // WMI's CIM_UINT32 is carried in a VT_I4 variant.
            inner.vt = VT_I4;
            inner.Anonymous.lVal = value as i32;
            let put = self.inner.Put(&BSTR::from(name), 0, &variant, 0);
            let _ = VariantClear(&mut variant);
            put?;
        }
        Ok(())
    }

    pub fn put_string(&self, name: &str, value: &str) -> Result<(), WmiError> {
        let mut variant = VARIANT::from(BSTR::from(value));
        let result = unsafe { self.inner.Put(&BSTR::from(name), 0, &variant, 0) };
        unsafe {
            let _ = VariantClear(&mut variant);
        }
        result.map_err(WmiError::from)
    }

    pub fn put_u8_array(&self, name: &str, bytes: &[u8]) -> Result<(), WmiError> {
        let array = unsafe { SafeArrayCreateVector(VT_UI1, 0, bytes.len() as u32) };
        if array.is_null() {
            return Err(WmiError::Com(windows::core::Error::from_hresult(
                windows::Win32::Foundation::E_OUTOFMEMORY,
            )));
        }
        let mut variant = VARIANT::default();
        unsafe {
            let inner = &mut *variant.Anonymous.Anonymous;
            inner.vt = VT_ARRAY | VT_UI1;
            inner.Anonymous.parray = array;
        }
        let result = (|| unsafe {
            for (index, byte) in bytes.iter().enumerate() {
                SafeArrayPutElement(array, &(index as i32), byte as *const u8 as *const c_void)?;
            }
            self.inner.Put(&BSTR::from(name), 0, &variant, 0)
        })();
        unsafe {
            let _ = VariantClear(&mut variant);
        }
        result.map_err(WmiError::from)
    }

    pub fn put_object(&self, name: &str, object: &WmiObject) -> Result<(), WmiError> {
        let unknown: IUnknown = object.inner.cast()?;
        let mut variant = VARIANT::default();
        unsafe {
            let inner = &mut *variant.Anonymous.Anonymous;
            inner.vt = VT_UNKNOWN;
            inner.Anonymous.punkVal = ManuallyDrop::new(Some(unknown));
            let put = self.inner.Put(&BSTR::from(name), 0, &variant, 0);
            let _ = VariantClear(&mut variant);
            put?;
        }
        Ok(())
    }

    pub fn spawn_instance(&self) -> Result<WmiObject, WmiError> {
        Ok(WmiObject::new(unsafe { self.inner.SpawnInstance(0)? }))
    }

    pub fn get_method(&self, name: &str) -> Result<(WmiObject, WmiObject), WmiError> {
        let mut in_signature = None;
        let mut out_signature = None;
        unsafe {
            self.inner
                .GetMethod(&BSTR::from(name), 0, &mut in_signature, &mut out_signature)?;
        }
        Ok((
            WmiObject::new(in_signature.ok_or(WmiError::Empty)?),
            WmiObject::new(out_signature.ok_or(WmiError::Empty)?),
        ))
    }
}

fn array_length(lower: i32, upper: i32) -> Result<usize, WmiError> {
    let length = i64::from(upper) - i64::from(lower) + 1;
    if !(0..=4096).contains(&length) {
        return Err(WmiError::Limit);
    }
    Ok(length as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_deadline_is_shared_and_exhausted_budget_never_becomes_a_wait() {
        let now = std::time::Instant::now();
        let deadline = now + std::time::Duration::from_millis(200);
        assert_eq!(query_remaining_ms(deadline, now).unwrap(), 200);
        assert_eq!(
            query_remaining_ms(deadline, now + std::time::Duration::from_millis(150)).unwrap(),
            50
        );
        for at in [deadline, deadline + std::time::Duration::from_secs(1)] {
            assert!(matches!(
                query_remaining_ms(deadline, at),
                Err(WmiError::Limit)
            ));
        }
        assert!(matches!(
            query_remaining_ms(deadline, deadline - std::time::Duration::from_micros(500)),
            Err(WmiError::Limit)
        ));
    }

    #[test]
    fn firmware_array_bounds_cannot_overflow_or_exceed_budget() {
        assert_eq!(array_length(0, 3).unwrap(), 4);
        assert_eq!(array_length(0, -1).unwrap(), 0);
        assert!(array_length(i32::MIN, i32::MAX).is_err());
        assert!(array_length(0, 4096).is_err());
        assert!(array_length(2, 0).is_err());
    }
}
