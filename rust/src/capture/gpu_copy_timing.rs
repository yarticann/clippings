//! Optional asynchronous D3D11 timestamp queries. No flush or CPU readback.
use std::ffi::c_void;
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_ASYNC_GETDATA_DONOTFLUSH, D3D11_QUERY_DATA_TIMESTAMP_DISJOINT, D3D11_QUERY_DESC,
    D3D11_QUERY_TIMESTAMP, D3D11_QUERY_TIMESTAMP_DISJOINT, ID3D11Asynchronous, ID3D11Device,
    ID3D11DeviceContext, ID3D11Query,
};
use windows::core::Interface;

pub struct GpuCopyTimer {
    disjoint: ID3D11Asynchronous,
    start: ID3D11Asynchronous,
    end: ID3D11Asynchronous,
    pending: bool,
    last_sample: Option<Instant>,
    last_check: Option<Instant>,
}

impl GpuCopyTimer {
    pub fn new(device: &ID3D11Device) -> Option<Self> {
        if std::env::var_os("CLIPPINGS_GPU_TIMING").is_none() {
            return None;
        }
        unsafe fn query(
            device: &ID3D11Device,
            kind: windows::Win32::Graphics::Direct3D11::D3D11_QUERY,
        ) -> Option<ID3D11Asynchronous> {
            let desc = D3D11_QUERY_DESC {
                Query: kind,
                MiscFlags: 0,
            };
            let mut result: Option<ID3D11Query> = None;
            unsafe { device.CreateQuery(&desc, Some(&mut result)) }.ok()?;
            result?.cast().ok()
        }
        Some(Self {
            disjoint: unsafe { query(device, D3D11_QUERY_TIMESTAMP_DISJOINT) }?,
            start: unsafe { query(device, D3D11_QUERY_TIMESTAMP) }?,
            end: unsafe { query(device, D3D11_QUERY_TIMESTAMP) }?,
            pending: false,
            last_sample: None,
            last_check: None,
        })
    }

    /// Return a completed sample, and start at most one new sample per second.
    pub unsafe fn begin(&mut self, context: &ID3D11DeviceContext) -> (Option<u64>, bool) {
        let mut sample = None;
        if self.pending
            && self
                .last_check
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(1))
        {
            self.last_check = Some(Instant::now());
            unsafe fn read<T>(
                context: &ID3D11DeviceContext,
                query: &ID3D11Asynchronous,
                value: &mut T,
            ) -> bool {
                let result = unsafe {
                    (Interface::vtable(context).GetData)(
                        Interface::as_raw(context),
                        Interface::as_raw(query),
                        (value as *mut T).cast::<c_void>(),
                        std::mem::size_of::<T>() as u32,
                        D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32,
                    )
                };
                result.0 == 0
            }
            let mut disjoint = D3D11_QUERY_DATA_TIMESTAMP_DISJOINT::default();
            let (mut start, mut end) = (0u64, 0u64);
            if unsafe { read(context, &self.disjoint, &mut disjoint) }
                && unsafe { read(context, &self.start, &mut start) }
                && unsafe { read(context, &self.end, &mut end) }
            {
                self.pending = false;
                if !disjoint.Disjoint.as_bool() && disjoint.Frequency > 0 && end >= start {
                    sample = Some(
                        ((u128::from(end - start) * 1_000_000_000) / u128::from(disjoint.Frequency))
                            .min(u128::from(u64::MAX)) as u64,
                    );
                }
            }
        }
        let due = !self.pending
            && self
                .last_sample
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(1));
        if due {
            unsafe {
                context.Begin(&self.disjoint);
                context.End(&self.start);
            }
            self.last_sample = Some(Instant::now());
        }
        (sample, due)
    }

    pub unsafe fn end(&mut self, context: &ID3D11DeviceContext) {
        unsafe {
            context.End(&self.end);
            context.End(&self.disjoint);
        }
        self.pending = true;
    }
}
