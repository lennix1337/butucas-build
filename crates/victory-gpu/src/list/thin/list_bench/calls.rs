//! Every host command of the bench's frames, counted (`LISTBENCH_CALLS=1`): the slots of the
//! driver's command list table are pointed at small stubs that add one and jump on, so what the
//! layer records on its own (clamp passes, card fills, held barriers) is counted with what the
//! title asked for. The count costs a locked add a call: a run that counts times nothing.
//! Bench only; the table is put back before the process goes on.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, PAGE_READWRITE, VirtualAlloc, VirtualProtect,
};

/// The methods of `ID3D12GraphicsCommandList` in the table's order, up to `Barrier` of the
/// seventh interface.
const NAMES: [&str; 81] = [
    "QueryInterface", "AddRef", "Release", "GetPrivateData", "SetPrivateData", "SetPrivateDataInterface", "SetName",
    "GetDevice", "GetType", "Close", "Reset", "ClearState", "DrawInstanced", "DrawIndexedInstanced", "Dispatch",
    "CopyBufferRegion", "CopyTextureRegion", "CopyResource", "CopyTiles", "ResolveSubresource",
    "IASetPrimitiveTopology", "RSSetViewports", "RSSetScissorRects", "OMSetBlendFactor", "OMSetStencilRef",
    "SetPipelineState", "ResourceBarrier", "ExecuteBundle", "SetDescriptorHeaps", "SetComputeRootSignature",
    "SetGraphicsRootSignature", "SetComputeRootDescriptorTable", "SetGraphicsRootDescriptorTable",
    "SetComputeRoot32BitConstant", "SetGraphicsRoot32BitConstant", "SetComputeRoot32BitConstants",
    "SetGraphicsRoot32BitConstants", "SetComputeRootConstantBufferView", "SetGraphicsRootConstantBufferView",
    "SetComputeRootShaderResourceView", "SetGraphicsRootShaderResourceView", "SetComputeRootUnorderedAccessView",
    "SetGraphicsRootUnorderedAccessView", "IASetIndexBuffer", "IASetVertexBuffers", "SOSetTargets",
    "OMSetRenderTargets", "ClearDepthStencilView", "ClearRenderTargetView", "ClearUnorderedAccessViewUint",
    "ClearUnorderedAccessViewFloat", "DiscardResource", "BeginQuery", "EndQuery", "ResolveQueryData",
    "SetPredication", "SetMarker", "BeginEvent", "EndEvent", "ExecuteIndirect", "AtomicCopyBufferUINT",
    "AtomicCopyBufferUINT64", "OMSetDepthBounds", "SetSamplePositions", "ResolveSubresourceRegion",
    "SetViewInstanceMask", "WriteBufferImmediate", "SetProtectedResourceSession", "BeginRenderPass",
    "EndRenderPass", "InitializeMetaCommand", "ExecuteMetaCommand", "BuildRaytracingAccelerationStructure",
    "EmitRaytracingAccelerationStructurePostbuildInfo", "CopyRaytracingAccelerationStructure", "SetPipelineState1",
    "DispatchRays", "RSSetShadingRate", "RSSetShadingRateImage", "DispatchMesh", "Barrier",
];

static COUNTS: [AtomicU64; NAMES.len()] = [const { AtomicU64::new(0) }; NAMES.len()];
/// `mov rax, count; lock inc qword [rax]; mov rax, method; jmp rax`.
const STUB: usize = 26;

pub(super) struct Calls {
    table: *mut usize,
    methods: [usize; NAMES.len()],
}

impl Calls {
    /// Points the table of `device`'s command lists at the stubs.
    pub(super) fn on(device: &ID3D12Device) -> Calls {
        assert_eq!(std::mem::offset_of!(ID3D12GraphicsCommandList_Vtbl, ExecuteIndirect) / 8, 59);
        // SAFETY: a device of this process; the list is closed and dropped unused.
        let list: ID3D12GraphicsCommandList7 = unsafe {
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
            list.Close().unwrap();
            list.cast().expect("a command list with enhanced barriers")
        };
        // SAFETY: an interface pointer begins with its table's address.
        let table = unsafe { *(list.as_raw() as *const *mut usize) };
        // SAFETY: one page of our own, executable.
        let stubs = unsafe { VirtualAlloc(std::ptr::null(), NAMES.len() * STUB, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) };
        assert!(!stubs.is_null());
        let mut methods = [0usize; NAMES.len()];
        let mut ours = [0usize; NAMES.len()];
        for (i, method) in methods.iter_mut().enumerate() {
            // SAFETY: the table of the seventh interface holds this many methods.
            *method = unsafe { table.add(i).read() };
            let mut code = [0u8; STUB];
            code[..2].copy_from_slice(&[0x48, 0xb8]);
            code[2..10].copy_from_slice(&(COUNTS[i].as_ptr() as u64).to_le_bytes());
            code[10..14].copy_from_slice(&[0xf0, 0x48, 0xff, 0x00]);
            code[14..16].copy_from_slice(&[0x48, 0xb8]);
            code[16..24].copy_from_slice(&(*method as u64).to_le_bytes());
            code[24..].copy_from_slice(&[0xff, 0xe0]);
            // SAFETY: inside the page allocated for them.
            unsafe {
                let at = stubs.cast::<u8>().add(i * STUB);
                at.copy_from_nonoverlapping(code.as_ptr(), STUB);
                ours[i] = at as usize;
            }
        }
        let calls = Calls { table, methods };
        calls.point(&ours);
        calls
    }

    fn point(&self, at: &[usize; NAMES.len()]) {
        let mut old = 0;
        // SAFETY: the table is `NAMES.len()` pointers; its protection is put back.
        unsafe {
            assert!(VirtualProtect(self.table.cast(), NAMES.len() * 8, PAGE_READWRITE, &mut old) != 0);
            self.table.copy_from_nonoverlapping(at.as_ptr(), NAMES.len());
            VirtualProtect(self.table.cast(), NAMES.len() * 8, old, &mut old);
        }
    }

    /// The counts since the last take.
    pub(super) fn take(&self) -> Vec<u64> {
        COUNTS.iter().map(|c| c.swap(0, Relaxed)).collect()
    }

    pub(super) fn name(i: usize) -> &'static str {
        NAMES[i]
    }
}

impl Drop for Calls {
    fn drop(&mut self) {
        self.point(&self.methods);
    }
}
