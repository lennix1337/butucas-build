//! Public NVAPI SDK R620, Windows x64 MSVC, pinned source:
//! https://github.com/NVIDIA/nvapi/tree/51e5aae4bc40c3ccd3fb7d4dfd94256e7bfc496e
//! nvapi.h:18257-18390,18507-18571; nvapi_lite_common.h defines
//! NvBool as NvU8, MAKE_NVAPI_VERSION, and pack(8).
//! No QueryInterface IDs, private exports, or inferred parameter fields.
//!
//! SPDX-FileCopyrightText: Copyright (c) 2019-2026 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
//! SPDX-License-Identifier: MIT
//!
//! Permission is hereby granted, free of charge, to any person obtaining a
//! copy of this software and associated documentation files (the "Software"),
//! to deal in the Software without restriction, including without limitation
//! the rights to use, copy, modify, merge, publish, distribute, sublicense,
//! and/or sell copies of the Software, and to permit persons to whom the
//! Software is furnished to do so, subject to the following conditions:
//! The above copyright notice and this permission notice shall be included
//! in all copies or substantial portions of the Software.
//! THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS
//! OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
//! FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL
//! THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
//! LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
//! FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS
//! IN THE SOFTWARE.

use std::ffi::{c_char, c_void};

pub(super) const OK: i32 = 0;

#[repr(C)]
pub(super) struct SetSleepMode {
    version: u32,
    low_latency: u8,
    boost: u8,
    _pad: [u8; 2],
    minimum_interval_us: u32,
    use_markers_to_optimize: u8,
    use_min_queue_time: u8,
    reserved: [u8; 30],
}

impl SetSleepMode {
    pub(super) fn new(enabled: bool, boost: bool) -> Self {
        Self {
            version: version::<Self>(),
            low_latency: u8::from(enabled),
            boost: u8::from(enabled && boost),
            _pad: [0; 2],
            minimum_interval_us: 0, // uncapped: Reflex must not add an FPS limit
            use_markers_to_optimize: 0, // incomplete title marker provenance
            use_min_queue_time: 0,
            reserved: [0; 30],
        }
    }
}

#[repr(C)]
pub(super) struct SleepStatus {
    version: u32,
    pub(super) low_latency: u8,
    fs_vrr: u8,
    cpl_vsync: u8,
    _pad0: u8,
    pub(super) sleep_interval_us: u32,
    pub(super) game_sleep: u8,
    fullscreen_iflip: u8,
    fg_multiplier: u8,
    dfg_control: u8,
    dfg_frame_time_target_us: u32,
    reserved: [u8; 114],
    _pad1: [u8; 2],
}

impl SleepStatus {
    pub(super) fn new() -> Self {
        Self {
            version: version::<Self>(),
            low_latency: 0,
            fs_vrr: 0,
            cpl_vsync: 0,
            _pad0: 0,
            sleep_interval_us: 0,
            game_sleep: 0,
            fullscreen_iflip: 0,
            fg_multiplier: 0,
            dfg_control: 0,
            dfg_frame_time_target_us: 0,
            reserved: [0; 114],
            _pad1: [0; 2],
        }
    }
}

#[repr(C)]
pub(super) struct LatencyMarker {
    version: u32,
    _pad0: u32,
    frame_id: u64,
    marker_type: i32,
    _pad1: u32,
    reserved0: u64,
    reserved: [u8; 56],
}

impl LatencyMarker {
    pub(super) fn new(frame_id: u64, marker_type: i32) -> Self {
        Self {
            version: version::<Self>(),
            _pad0: 0,
            frame_id,
            marker_type,
            _pad1: 0,
            reserved0: 0,
            reserved: [0; 56],
        }
    }
}

const fn version<T>() -> u32 {
    size_of::<T>() as u32 | (1 << 16)
}

// x64 layout of the public *_V1 structs, with explicit padding and all
// reserved bytes zero, per the official SDK's pack(8) declarations.
const _: () = {
    assert!(size_of::<SetSleepMode>() == 44);
    assert!(std::mem::offset_of!(SetSleepMode, minimum_interval_us) == 8);
    assert!(std::mem::offset_of!(SetSleepMode, use_markers_to_optimize) == 12);
    assert!(size_of::<SleepStatus>() == 136);
    assert!(std::mem::offset_of!(SleepStatus, sleep_interval_us) == 8);
    assert!(std::mem::offset_of!(SleepStatus, game_sleep) == 12);
    assert!(std::mem::offset_of!(SleepStatus, dfg_frame_time_target_us) == 16);
    assert!(size_of::<LatencyMarker>() == 88);
    assert!(std::mem::offset_of!(LatencyMarker, frame_id) == 8);
    assert!(std::mem::offset_of!(LatencyMarker, marker_type) == 16);
    assert!(std::mem::offset_of!(LatencyMarker, reserved0) == 24);
};

unsafe extern "C" {
    pub(super) fn NvAPI_Initialize() -> i32;
    fn NvAPI_GetErrorMessage(status: i32, description: *mut c_char) -> i32;
    pub(super) fn NvAPI_D3D_SetSleepMode(device: *mut c_void, params: *mut SetSleepMode) -> i32;
    pub(super) fn NvAPI_D3D_GetSleepStatus(device: *mut c_void, params: *mut SleepStatus) -> i32;
    pub(super) fn NvAPI_D3D_Sleep(device: *mut c_void) -> i32;
    pub(super) fn NvAPI_D3D_SetLatencyMarker(
        device: *mut c_void,
        params: *mut LatencyMarker,
    ) -> i32;
}

pub(super) fn error(code: i32) -> String {
    let mut text = [0 as c_char; 64]; // NvAPI_ShortString
    // SAFETY: official SDK status and writable NvAPI_ShortString.
    let status = unsafe { NvAPI_GetErrorMessage(code, text.as_mut_ptr()) };
    let bytes: Vec<u8> = text
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8)
        .collect();
    if status == OK {
        format!("{code}: {}", String::from_utf8_lossy(&bytes))
    } else {
        code.to_string()
    }
}
