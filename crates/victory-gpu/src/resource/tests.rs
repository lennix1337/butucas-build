//! Tests of resources: sizes and layouts, format stand-ins, room rules and placed textures.
//! Built from bytes the tests construct; nothing of the title is used.

use super::*;
use crate::object::slot;

#[test]
fn a8_unorm_is_not_in_the_r8_typeless_family() {
    // DXGI_FORMAT values: 60 R8_TYPELESS, 61 R8_UNORM, 62 R8_UINT,
    // 63 R8_SNORM, 64 R8_SINT, 65 A8_UNORM. The R8 typeless family is
    // 60..=64; A8_UNORM has no typeless family and cannot be cast to R8,
    // so it must stand alone rather than fold into R8_TYPELESS.
    assert_eq!(family(60), 60);
    for f in 61..=64 {
        assert_eq!(family(f), 60);
    }
    assert_eq!(family(65), 65);
    // Boundaries: 59 belongs to the preceding family, 66 is unmapped.
    assert_eq!(family(59), 53);
    assert_eq!(family(66), 66);
}

type Release = extern "system" fn(This) -> u32;
type Map = extern "system" fn(This, u32, *const c_void, *mut *mut u8) -> HRESULT;
type Address = extern "system" fn(This) -> u64;

const PROPERTIES: HeapProperties = HeapProperties {
    kind: 1,
    cpu_pages: 0,
    pool: 0,
    creation_nodes: 0,
    visible_nodes: 0,
};

fn buffer(width: u64) -> ResourceDesc {
    ResourceDesc {
        dimension: BUFFER,
        alignment: 0,
        width,
        height: 1,
        depth_or_array_size: 1,
        mip_levels: 1,
        format: 0,
        sample_count: 1,
        sample_quality: 0,
        layout: 1,
        flags: 0,
    }
}

fn texture(width: u64, height: u32, format: u32, mips: u16) -> ResourceDesc {
    ResourceDesc {
        dimension: 3,
        width,
        height,
        format,
        mip_levels: mips,
        layout: 0,
        ..buffer(0)
    }
}

#[test]
fn texture_geometry_limits_preserve_valid_shapes() {
    let one = ResourceDesc { dimension: 2, depth_or_array_size: 2048, ..texture(16384, 1, 27, 15) };
    let two = ResourceDesc { depth_or_array_size: 2048, ..texture(16384, 16384, 27, 15) };
    let volume = ResourceDesc { dimension: TEXTURE_3D, depth_or_array_size: 2048, ..texture(1, 1, 27, 12) };
    let cube = ResourceDesc { depth_or_array_size: 6, ..texture(64, 64, 27, 7) };
    let full = texture(3, 5, 27, 0);
    for desc in [one, two, volume, cube, full, ResourceDesc { sample_count: 0, ..full }, buffer(u64::MAX)] {
        assert_eq!(texture_bounds_error(&desc), None, "{desc:?}");
    }
    assert_eq!(mip_count(&full), 3);
    for desc in [
        ResourceDesc { width: 16385, ..one },
        ResourceDesc { height: 2, ..one },
        ResourceDesc { depth_or_array_size: 2049, ..one },
        ResourceDesc { width: 16385, ..two },
        ResourceDesc { height: 16385, ..two },
        ResourceDesc { depth_or_array_size: 2049, ..two },
        ResourceDesc { width: 2049, ..volume },
        ResourceDesc { height: 2049, ..volume },
        ResourceDesc { depth_or_array_size: 2049, ..volume },
        ResourceDesc { mip_levels: 13, ..volume },
        ResourceDesc { mip_levels: 16, ..two },
        ResourceDesc { width: 1, height: 1, mip_levels: 2, ..two },
        ResourceDesc { width: 0, ..two },
        ResourceDesc { height: 0, ..two },
        ResourceDesc { depth_or_array_size: 0, ..two },
        ResourceDesc { sample_count: 33, ..two },
        ResourceDesc { width: u64::MAX, ..two },
        ResourceDesc { dimension: 0, ..two },
    ] {
        assert!(texture_bounds_error(&desc).is_some(), "{desc:?}");
        assert_eq!(footprint(&desc), None);
    }
}

#[cfg(windows)]
#[test]
fn host_texture_sample_geometry_is_checked_after_translation() {
    let single = texture(64, 64, 27, 0);
    let multi = ResourceDesc { sample_count: 4, flags: 1, ..texture(64, 64, 28, 1) };
    assert!(host_texture_sample_error(&single).is_none());
    assert!(host_texture_sample_error(&multi).is_none());
    for desc in [
        ResourceDesc { sample_count: 0, ..single },
        ResourceDesc { sample_count: 33, ..multi },
        ResourceDesc { mip_levels: 0, ..multi },
        ResourceDesc { mip_levels: 2, ..multi },
        ResourceDesc { dimension: TEXTURE_3D, ..multi },
        ResourceDesc { flags: 0, ..multi },
    ] {
        assert!(host_texture_sample_error(&desc).is_some(), "{desc:?}");
    }
}

#[test]
fn invalid_texture_creation_fails_before_memory_is_used() {
    let null = std::ptr::null();
    let desc = texture(64, 64, 28, 8); // only seven levels fit
    let extended = ResourceDesc1::from_desc(desc);
    let mut out = null;
    assert_eq!(create_committed(null, &PROPERTIES, 0, &desc, 0, null.cast(), &RESOURCE_IIDS[0], &mut out), E_INVALIDARG);
    assert!(out.is_null());
    let placed_heap = heap(KIB_64);
    assert_eq!(create_placed(null, placed_heap, 0, &desc, 0, null.cast(), &RESOURCE_IIDS[0], &mut out), E_INVALIDARG);
    assert!(out.is_null());
    let title_byte = 0u8;
    assert_eq!(create_at_address(null, (&raw const title_byte) as u64, &extended, 0, null.cast(), &RESOURCE_IIDS[0], &mut out), E_INVALIDARG);
    assert!(out.is_null());
    slot::<Release>(placed_heap, 0x10)(placed_heap);
}

#[cfg(windows)]
#[test]
fn streamed_texture_description_rejects_invalid_geometry_before_host_creation() {
    let invalid = texture(16385, 1, 28, 1);
    let words = resource_words(&invalid);
    assert!(placed_layout(&words).is_none());
    assert!(placed_host_desc(&words).is_none());
    let valid = texture(64, 64, 27, 0);
    let host = placed_host_desc(&resource_words(&valid)).expect("valid typeless texture");
    assert_eq!((host.Width, host.Height, host.MipLevels), (64, 64, 0));
}

#[test]
fn allocation_info2_walks_unaligned_sixty_four_byte_descriptions() {
    let plain = [buffer(1), buffer(KIB_64 + 1), buffer(3 * KIB_64)];
    // The ABI's raw 64-byte slots, deliberately unaligned. Fill the
    // padding and mip region with nonzero bytes: neither is a field of
    // the projected description.
    #[repr(align(8))]
    struct Raw([u8; 1 + 3 * 64]);
    let mut storage = Raw([0xa5; 1 + 3 * 64]);
    let raw = &mut storage.0;
    for (i, d) in plain.iter().enumerate() {
        let at = 1 + i * 64;
        raw[at..at + 4].copy_from_slice(&d.dimension.to_le_bytes());
        raw[at + 8..at + 16].copy_from_slice(&d.alignment.to_le_bytes());
        raw[at + 16..at + 24].copy_from_slice(&d.width.to_le_bytes());
        raw[at + 24..at + 28].copy_from_slice(&d.height.to_le_bytes());
        raw[at + 28..at + 30].copy_from_slice(&d.depth_or_array_size.to_le_bytes());
        raw[at + 30..at + 32].copy_from_slice(&d.mip_levels.to_le_bytes());
        for (j, word) in [d.format, d.sample_count, d.sample_quality, d.layout, d.flags].iter().enumerate() {
            raw[at + 32 + j * 4..at + 36 + j * 4].copy_from_slice(&word.to_le_bytes());
        }
    }
    let mut total = AllocationInfo { size: 0, alignment: 0 };
    let mut each = std::array::from_fn::<_, 3, _>(|_| AllocationInfo1 { offset: 0, alignment: 0, size: 0 });
    allocation_info2(&mut total, std::ptr::null(), 0, 3, raw[1..].as_ptr().cast(), each.as_mut_ptr());
    assert_eq!(total, AllocationInfo { size: 6 * KIB_64, alignment: KIB_64 });
    assert_eq!(each.map(|x| (x.offset, x.size, x.alignment)), [
        (0, KIB_64, KIB_64),
        (KIB_64, 2 * KIB_64, KIB_64),
        (3 * KIB_64, 3 * KIB_64, KIB_64),
    ]);
}

#[test]
fn desc1_creation_preserves_console_formats_that_share_host_feedback_numbers() {
    let null = std::ptr::null();
    for format in [189, 190] {
        let d = ResourceDesc1::from_desc(texture(64, 64, format, 1));
        let mut committed = null;
        assert_eq!(create_committed3(null, &PROPERTIES, 0, &d, 0, null.cast(), null, 0, null.cast(), &RESOURCE_IIDS[0], &mut committed), S_OK);
        assert_eq!(resource(committed).desc.format, format);
        slot::<Release>(committed, 0x10)(committed);
        let title = vec![0u8; KIB_64 as usize];
        let mut at = null;
        assert_eq!(create_at_address(null, title.as_ptr() as u64, &d, 0, null.cast(), &RESOURCE_IIDS[0], &mut at), S_OK);
        assert_eq!(resource(at).desc.format, format);
        slot::<Release>(at, 0x10)(at);
    }
}

fn heap(size: u64) -> This {
    let desc = HeapDesc {
        size,
        properties: PROPERTIES,
        alignment: 0,
        flags: 0,
    };
    let mut heap = std::ptr::null();
    assert_eq!(
        create_heap(std::ptr::null(), &desc, &HEAP_IIDS[0], &mut heap),
        S_OK
    );
    heap
}

/// Only a resource made at an address the title mapped can lose its
/// memory while it lives (`crate::texture::staged` asks only of those).
#[test]
fn only_resources_at_a_title_address_may_lose_their_memory() {
    let null = std::ptr::null();
    let committed = test_buffer(256);
    assert!(!at_title_address(committed));
    let heap = heap(KIB_64);
    let mut placed = null;
    assert_eq!(create_placed(null, heap, 0, &texture(64, 64, 28, 1), 0, null.cast(), &RESOURCE_IIDS[0], &mut placed), S_OK);
    assert!(!at_title_address(placed));
    let title = vec![0u8; KIB_64 as usize];
    let mut at = null;
    assert_eq!(
        create_at_address(null, title.as_ptr() as u64, &ResourceDesc1::from_desc(texture(64, 64, 28, 1)), 0, null.cast(), &RESOURCE_IIDS[0], &mut at),
        S_OK
    );
    assert!(at_title_address(at));
    assert!(!at_title_address(null));
    for r in [committed, placed, at, heap] {
        slot::<Release>(r, 0x10)(r);
    }
}

#[test]
fn heaps_are_zeroed_aligned_memory() {
    let heap = heap(1 << 20);
    // SAFETY: a heap we just made.
    let memory = unsafe { &(*heap.cast::<Heap>()).memory };
    assert_eq!(memory.ptr.as_ptr() as u64 % KIB_64, 0);
    let mut back = std::mem::MaybeUninit::<HeapDesc>::uninit();
    slot::<extern "system" fn(This, *mut HeapDesc)>(heap, 0x40)(heap, back.as_mut_ptr());
    // SAFETY: written above.
    assert_eq!(unsafe { back.assume_init() }.size, 1 << 20);
    assert_eq!(slot::<Release>(heap, 0x10)(heap), 0);

    let bad = HeapDesc {
        size: 1 << 20,
        properties: PROPERTIES,
        alignment: 3,
        flags: 0,
    };
    let mut out = std::ptr::null();
    assert_eq!(
        create_heap(std::ptr::null(), &bad, &HEAP_IIDS[0], &mut out),
        E_INVALIDARG
    );
}

#[test]
fn device_setup_heap_properties_and_resources_at_addresses() {
    let device = crate::device::device();
    // GetCustomHeapProperties (0xd0): the struct comes back through the
    // hidden first argument, which is also returned.
    type Custom =
        extern "system" fn(*mut HeapProperties, This, u32, u32) -> *mut HeapProperties;
    let mut p = PROPERTIES;
    let back = slot::<Custom>(device, 0xd0)(&mut p, device, 1, 2);
    assert_eq!(back, &raw mut p);
    assert_eq!(
        (
            p.kind,
            p.cpu_pages,
            p.pool,
            p.creation_nodes,
            p.visible_nodes
        ),
        (4, 3, 1, 1, 1),
        "upload: custom, write-back, L0"
    );
    slot::<Custom>(device, 0xd0)(&mut p, device, 1, 1);
    assert_eq!(p.cpu_pages, 1, "default: not CPU-visible");

    // 0x428: a buffer over memory the title owns, as the title asks.
    type At = extern "system" fn(
        This,
        u64,
        *const ResourceDesc,
        u32,
        *const c_void,
        *const Iid,
        *mut This,
    ) -> HRESULT;
    let memory = vec![0u8; 0x1_0000];
    let address = memory.as_ptr() as u64;
    let mut r = std::ptr::null();
    let create = slot::<At>(device, 0x428);
    let desc = buffer(0x1_0000);
    let null = std::ptr::null();
    assert_eq!(
        create(
            device,
            address,
            &desc,
            u32::MAX,
            null,
            &RESOURCE_IIDS[0],
            &mut r
        ),
        0
    );
    assert_eq!(slot::<Address>(r, 0x58)(r), address);
    assert_eq!(slot::<Release>(r, 0x10)(r), 0);
    // The title's memory is still there after the release.
    assert_eq!(memory[0xffff], 0);
    assert_ne!(
        create(device, 0, &desc, u32::MAX, null, &RESOURCE_IIDS[0], &mut r),
        0
    );
}

#[test]
fn sizes_cover_every_mip() {
    let size = |d: &ResourceDesc| footprint(d).map(|i| i.size);
    assert_eq!(size(&buffer(256)), Some(KIB_64));
    // Textures take their console layout and its alignment (4 KiB
    // standard swizzle when the description leaves it to the library):
    // 512x512 BC7 with 10 mips is 0x56000 bytes, 4 KiB aligned, as on
    // the console.
    let layout = |d: &ResourceDesc| texture_layout(d).unwrap().size;
    let rgba = texture(256, 256, 28, 0);
    assert_eq!(size(&rgba), Some(layout(&rgba).next_multiple_of(4096)));
    let bc7 = footprint(&texture(512, 512, 98, 10));
    let console = AllocationInfo {
        size: 0x56000,
        alignment: 0x1000,
    };
    assert_eq!(bc7, Some(console));
    assert!(layout(&rgba) >= 4 * (256 * 256 * 4) / 3, "every mip");
    // BC1 is 8 bytes per 4x4 block: 1024x1024, one mip = 512 KiB.
    assert_eq!(size(&texture(1024, 1024, 71, 1)), Some(512 << 10));
    assert_eq!(size(&texture(16, 16, 66, 1)), None, "1-bit format");
    // Linear layout (1) and an explicit mode (64 KiB display, 0x10a).
    let linear = ResourceDesc {
        layout: 1,
        ..texture(100, 60, 28, 1)
    };
    assert_eq!(
        texture_layout(&linear).unwrap().planes[0]
            .layout
            .desc
            .swizzle
            .0,
        0
    );
    let display = ResourceDesc {
        layout: 0x10a,
        ..texture(100, 60, 28, 1)
    };
    assert_eq!(
        texture_layout(&display).unwrap().planes[0]
            .layout
            .desc
            .swizzle
            .0,
        10
    );

    let mut info = AllocationInfo {
        size: 0,
        alignment: 0,
    };
    let descs = [buffer(100), texture(256, 256, 28, 0)];
    allocation_info(&mut info, std::ptr::null(), 0, 2, descs.as_ptr());
    assert_eq!(
        info,
        AllocationInfo {
            size: KIB_64 + size(&descs[1]).unwrap(),
            alignment: KIB_64
        }
    );
    allocation_info(&mut info, std::ptr::null(), 0, 1, &texture(1, 1, 999, 1));
    assert_eq!(info.size, u64::MAX);
}

#[test]
fn upload_footprints_follow_the_pc_rules() {
    let null = std::ptr::null();
    let mut layouts = [NO_FOOTPRINT; 2];
    let (mut rows, mut sizes, mut total) = ([0; 2], [0; 2], 0);
    let mut footprints = |desc: &ResourceDesc, first, count| {
        let (l, r, s) = (layouts.as_mut_ptr(), rows.as_mut_ptr(), sizes.as_mut_ptr());
        copyable_footprints(null, desc, first, count, 0, l, r, s, &mut total);
        (layouts, rows, sizes, total)
    };
    // 100x60 RGBA8, 2 mips: 400-byte rows pitched to 512.
    let (l, r, s, t) = footprints(&texture(100, 60, 28, 2), 0, 2);
    assert_eq!((l[0].row_pitch, r[0], s[0]), (512, 60, 400));
    // Mip 1 (50x30, 200-byte rows) starts after 59 pitched rows and one
    // packed row, rounded up to 512.
    assert_eq!(l[1].offset, (512 * 59 + 400u64).next_multiple_of(512));
    assert_eq!((l[1].width, l[1].height, r[1]), (50, 30, 30));
    assert_eq!(t, l[1].offset + 256 * 29 + 200);
    // BC1: rows of 4x4 blocks, 8 bytes each.
    let (_, r, s, _) = footprints(&texture(64, 64, 71, 1), 0, 1);
    assert_eq!((r[0], s[0]), (16, 128));
    let (_, _, _, t) = footprints(&texture(64, 64, 71, 1), 1, 1);
    assert_eq!(t, u64::MAX, "no second subresource");
}

#[test]
fn depth_stencil_footprints_follow_the_pc_plane_order() {
    // Native D3D12 reports the same layout for both depth/stencil families
    // and their view formats. Mips vary fastest, then array slices, then planes.
    let expected = [
        (512, 39, 16, 8),
        (4_608, 39, 8, 4),
        (6_656, 39, 16, 8),
        (10_752, 39, 8, 4),
        (12_800, 60, 16, 8),
        (16_896, 60, 8, 4),
        (18_944, 60, 16, 8),
        (23_040, 60, 8, 4),
    ];
    for format in (19..=22).chain(44..=47) {
        let desc = ResourceDesc {
            depth_or_array_size: 2,
            ..texture(16, 8, format, 2)
        };
        let mut layouts = [NO_FOOTPRINT; 8];
        let (mut rows, mut sizes, mut total) = ([0; 8], [0; 8], 0);
        copyable_footprints(
            std::ptr::null(),
            &desc,
            0,
            8,
            512,
            layouts.as_mut_ptr(),
            rows.as_mut_ptr(),
            sizes.as_mut_ptr(),
            &mut total,
        );

        assert_eq!(
            layouts.map(|l| (l.offset, l.format, l.width, l.height)),
            expected,
            "format {format}"
        );
        assert!(
            layouts.iter().all(|l| l.depth == 1 && l.row_pitch == 512),
            "format {format}"
        );
        assert_eq!(rows, [8, 4, 8, 4, 8, 4, 8, 4], "format {format}");
        assert_eq!(sizes, [64, 32, 64, 32, 16, 8, 16, 8], "format {format}");
        assert_eq!(total, 24_072, "format {format}");
        assert!(subresource(&desc, 8).is_none(), "format {format}");
    }
}

/// A 4x4 texture filled from a title buffer through our list and queue,
/// then read back from the host GPU.
#[cfg(windows)]
#[test]
fn buffer_data_reaches_the_host_texture() {
    use windows::Win32::Graphics::Direct3D12::*;
    let Some(host) = crate::host::host() else {
        return; // no host GPU here
    };
    let null = std::ptr::null();
    let iid = &RESOURCE_IIDS[0];
    const COPY_DEST: u32 = 0x400;
    let (mut image, mut source) = (null, null);
    let rgba = texture(4, 4, 28, 1);
    assert_eq!(
        create_committed(
            null,
            &PROPERTIES,
            0,
            &rgba,
            COPY_DEST,
            null.cast(),
            iid,
            &mut image
        ),
        S_OK
    );
    assert_eq!(
        create_committed(
            null,
            &PROPERTIES,
            0,
            &buffer(1024),
            0,
            null.cast(),
            iid,
            &mut source
        ),
        S_OK
    );
    let (data, _) = buffer_bytes(source).unwrap();
    // SAFETY: the buffer holds 1024 bytes.
    let bytes = unsafe { std::slice::from_raw_parts_mut(data, 1024) };
    for (i, b) in bytes.iter_mut().enumerate() {
        *b = (i % 251) as u8;
    }

    let queue_iid = guid(
        0x0ec870a6,
        0x5d7e,
        0x4c22,
        [0x8c, 0xfc, 0x5b, 0xaa, 0xe0, 0x76, 0x16, 0xed],
    );
    let allocator_iid = guid(
        0x6102dee4,
        0xaf59,
        0x4b09,
        [0xb9, 0x99, 0xb4, 0x4d, 0x73, 0xf0, 0x9b, 0x24],
    );
    let list_iid = guid(
        0x5b160d0f,
        0xac1b,
        0x4185,
        [0x8b, 0xa8, 0xb3, 0xae, 0x42, 0xa5, 0xa4, 0x55],
    );
    let (mut queue, mut allocator, mut list) = (null, null, null);
    let queue_desc = [0u32; 4];
    assert_eq!(
        crate::queue::create(null, queue_desc.as_ptr().cast(), &queue_iid, &mut queue),
        S_OK
    );
    assert_eq!(
        crate::list::create_allocator(null, 0, &allocator_iid, &mut allocator),
        S_OK
    );
    assert_eq!(
        crate::list::create_list(null, 0, 0, allocator, null, &list_iid, &mut list),
        S_OK
    );

    #[repr(C)]
    struct Location {
        resource: This,
        kind: u32,
        footprint: PlacedFootprint,
    }
    let rows = PlacedFootprint {
        offset: 0,
        format: 28,
        width: 4,
        height: 4,
        depth: 1,
        row_pitch: 256,
    };
    let to = Location {
        resource: image,
        kind: 0,
        footprint: PlacedFootprint { offset: 0, ..rows },
    };
    let from = Location {
        resource: source,
        kind: 1,
        footprint: rows,
    };
    type Copy =
        extern "system" fn(This, *const Location, u32, u32, u32, *const Location, *const u8);
    slot::<Copy>(list, 0x80)(list, &to, 0, 0, 0, &from, null.cast());
    slot::<extern "system" fn(This) -> HRESULT>(list, 0x48)(list);
    slot::<extern "system" fn(This, u32, *const This)>(queue, 0x50)(queue, 1, &list);

    // Read the host texture back into a readback buffer.
    let readback_heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_READBACK,
        ..Default::default()
    };
    let readback_desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: 1024,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut readback: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a readback buffer.
    unsafe {
        host.device
            .CreateCommittedResource(
                &readback_heap,
                D3D12_HEAP_FLAG_NONE,
                &readback_desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut readback,
            )
            .unwrap();
    }
    let readback = readback.unwrap();
    let host_image = host_resource(image).unwrap();
    let back = host.new_list().unwrap();
    let (_, before) = host_transition(image, 0x800).unwrap();
    // The upload list holds the texture until it is reset.
    assert!(std::sync::Arc::strong_count(&host_copy(image).unwrap()) > 2);
    use windows::core::Interface;
    let out_to = Location {
        resource: readback.as_raw().cast_const().cast(),
        kind: 1,
        footprint: rows,
    };
    let out_from = Location {
        resource: host_image.as_raw().cast_const().cast(),
        kind: 0,
        footprint: to.footprint,
    };
    // SAFETY: an open list, live resources, locations in the host layout.
    unsafe {
        back.list.ResourceBarrier(&[crate::host::transition(
            host_image,
            D3D12_RESOURCE_STATES(before as i32),
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
        back.list.CopyTextureRegion(
            (&raw const out_to).cast(),
            0,
            0,
            0,
            (&raw const out_from).cast(),
            None,
        );
    }
    back.close();
    host.execute(&[&back]);
    let mut mapped = std::ptr::null_mut();
    // SAFETY: the copy finished (execute waits); the buffer is 1024 bytes.
    let read = unsafe {
        readback
            .Map(
                0,
                Some(&D3D12_RANGE {
                    Begin: 0,
                    End: 1024,
                }),
                Some(&mut mapped),
            )
            .unwrap();
        std::slice::from_raw_parts(mapped.cast::<u8>(), 1024)
    };
    for row in 0..4 {
        let at = row * 256;
        assert_eq!(read[at..at + 16], bytes[at..at + 16], "row {row}");
    }

    // The title's own read back: a 2x2 box of the texture, to (5, 1) of an
    // 8x4 destination. Its two rows land, and no other byte of the title's.
    let mut destination = null;
    assert_eq!(
        create_committed(null, &PROPERTIES, 0, &buffer(1024), 0, null.cast(), iid, &mut destination),
        S_OK
    );
    let (landing, _) = buffer_bytes(destination).unwrap();
    // SAFETY: the buffer holds 1024 bytes.
    unsafe { std::ptr::write_bytes(landing, 0xee, 1024) };
    let (mut allocator, mut list) = (null, null);
    assert_eq!(crate::list::create_allocator(null, 0, &allocator_iid, &mut allocator), S_OK);
    assert_eq!(crate::list::create_list(null, 0, 0, allocator, null, &list_iid, &mut list), S_OK);
    let part = Location {
        resource: destination,
        kind: 1,
        footprint: PlacedFootprint { width: 8, ..rows },
    };
    let of = Location {
        resource: image,
        kind: 0,
        footprint: to.footprint,
    };
    let region = [1u32, 1, 0, 3, 3, 1];
    slot::<Copy>(list, 0x80)(list, &part, 5, 1, 0, &of, region.as_ptr().cast());
    slot::<extern "system" fn(This) -> HRESULT>(list, 0x48)(list);
    slot::<extern "system" fn(This, u32, *const This)>(queue, 0x50)(queue, 1, &list);
    let mut expected = [0xeeu8; 1024];
    for row in 0..2 {
        let (at, from) = ((1 + row) * 256 + 5 * 4, (1 + row) * 256 + 4);
        expected[at..at + 8].copy_from_slice(&bytes[from..from + 8]);
    }
    let mut landed = [0u8; 1024];
    for _ in 0..2000 {
        // SAFETY: the buffer's 1024 bytes, which the landing writes.
        unsafe { std::ptr::copy_nonoverlapping(landing.cast_const(), landed.as_mut_ptr(), 1024) };
        if landed == expected {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(landed, expected);
}

/// A 16-bit depth texture the title also asks unordered access for gets
/// a colour twin, and the host copies one into the other, both ways: a
/// pattern put into the twin is copied to the depth texture, the twin
/// is overwritten with zeros, and the pattern comes back from the depth
/// texture. A copy the host does not allow ends the test (with the
/// debug layer's message under `VICTORY_D3D12_DEBUG=1` in a diagnostics
/// build).
#[cfg(windows)]
#[test]
fn a_depth_texture_and_its_twin_copy_into_each_other() {
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
    let Some(host) = crate::host::host() else {
        return; // no host GPU here
    };
    let null = std::ptr::null();
    const DEPTH_WRITE: u32 = 0x10;
    let desc = ResourceDesc {
        flags: 6,
        ..texture(4, 4, 55, 1)
    };
    let mut depth = null;
    assert_eq!(
        create_committed(
            null,
            &PROPERTIES,
            0,
            &desc,
            DEPTH_WRITE,
            null.cast(),
            &RESOURCE_IIDS[0],
            &mut depth
        ),
        S_OK
    );
    let host_depth = host_resource(depth).unwrap();
    let Some(twin) = twin_resource(depth) else {
        return; // twins are turned off
    };
    // SAFETY: live resources.
    let (d, t) = unsafe { (host_depth.GetDesc(), twin.GetDesc()) };
    // Both R16 typeless: one a depth texture, one with unordered access.
    assert_eq!((d.Format.0, d.Flags.0), (53, 2));
    assert_eq!((t.Format.0, t.Flags.0), (53, 4));

    // Four rows of four 16-bit texels, 256 bytes apart as copies place
    // them: the pattern, then as many zeros.
    let mut pattern = vec![0u8; 1024];
    for row in 0..4 {
        for b in 0..8 {
            pattern[row * 256 + b] = (1 + row * 8 + b) as u8;
        }
    }
    let (upload, data) = host.upload_buffer(2048).unwrap();
    // SAFETY: the buffer's mapping, 2048 bytes.
    unsafe {
        std::ptr::copy_nonoverlapping(pattern.as_ptr(), data, 1024);
        std::ptr::write_bytes(data.add(1024), 0, 1024);
    }
    let readback_heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_READBACK,
        ..Default::default()
    };
    let readback_desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: 1024,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut readback: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a readback buffer.
    unsafe {
        host.device
            .CreateCommittedResource(
                &readback_heap,
                D3D12_HEAP_FLAG_NONE,
                &readback_desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut readback,
            )
            .unwrap();
    }
    let readback = readback.unwrap();

    // A texture's one subresource; the four rows of a buffer at `offset`.
    let whole = |texture: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a borrowed pointer the location never releases.
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            SubresourceIndex: 0,
        },
    };
    let rows = |buffer: &ID3D12Resource, offset: u64| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: as above.
        pResource: unsafe { std::mem::transmute_copy(buffer) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: offset,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: DXGI_FORMAT(53),
                    Width: 4,
                    Height: 4,
                    Depth: 1,
                    RowPitch: 256,
                },
            },
        },
    };
    let (written, tested, source, dest) = (
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_DEPTH_WRITE,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    let moved = crate::host::transition;
    let list = host.new_list().unwrap();
    // SAFETY: an open list and live resources; the two textures are one
    // size in one format family.
    unsafe {
        let l = &list.list;
        // The pattern into the twin, the twin into the depth texture.
        l.ResourceBarrier(&[moved(twin, written, dest), moved(host_depth, tested, dest)]);
        l.CopyTextureRegion(&whole(twin), 0, 0, 0, &rows(&upload, 0), None);
        l.ResourceBarrier(&[moved(twin, dest, source)]);
        l.CopyResource(host_depth, twin);
        // Zeros over the twin, then the depth texture back into it.
        l.ResourceBarrier(&[moved(twin, source, dest)]);
        l.CopyTextureRegion(&whole(twin), 0, 0, 0, &rows(&upload, 1024), None);
        l.ResourceBarrier(&[moved(host_depth, dest, source)]);
        l.CopyResource(twin, host_depth);
        // The twin read back; both textures to the states they had.
        l.ResourceBarrier(&[moved(twin, dest, source)]);
        l.CopyTextureRegion(&rows(&readback, 0), 0, 0, 0, &whole(twin), None);
        l.ResourceBarrier(&[
            moved(twin, source, written),
            moved(host_depth, source, tested),
        ]);
    }
    list.close();
    host.execute(&[&list]);
    let mut mapped = std::ptr::null_mut();
    // SAFETY: the copies finished (execute waits); the buffer is 1024 bytes.
    let read = unsafe {
        readback
            .Map(
                0,
                Some(&D3D12_RANGE {
                    Begin: 0,
                    End: 1024,
                }),
                Some(&mut mapped),
            )
            .unwrap();
        std::slice::from_raw_parts(mapped.cast::<u8>(), 1024)
    };
    for row in 0..4 {
        let at = row * 256;
        assert_eq!(read[at..at + 8], pattern[at..at + 8], "row {row}");
    }
}

/// A depth texture with a stencil plane that the title also asks
/// unordered access for gets a twin of the stencil plane, and what
/// shaders write there is in the stencil plane once the list is closed:
/// a pattern put into the twin is read back from the plane.
#[cfg(windows)]
#[test]
fn a_stencil_planes_twin_reaches_the_plane() {
    use std::sync::atomic::Ordering::Relaxed;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
    let Some(host) = crate::host::host() else {
        return; // no host GPU here
    };
    let null = std::ptr::null();
    const DEPTH_WRITE: u32 = 0x10;
    let desc = ResourceDesc {
        flags: 6,
        ..texture(4, 4, 45, 1)
    };
    let mut depth = null;
    assert_eq!(
        create_committed(
            null,
            &PROPERTIES,
            0,
            &desc,
            DEPTH_WRITE,
            null.cast(),
            &RESOURCE_IIDS[0],
            &mut depth
        ),
        S_OK
    );
    let host_depth = host_resource(depth).unwrap();
    let Some(twin) = twin_resource(depth) else {
        return; // twins are turned off
    };
    // SAFETY: live resources.
    let (d, t) = unsafe { (host_depth.GetDesc(), twin.GetDesc()) };
    // R24G8 typeless with depth, R8 typeless with unordered access.
    assert_eq!((d.Format.0, d.Flags.0), (44, 2));
    assert_eq!((t.Format.0, t.Flags.0), (60, 4));

    // Four rows of four texels, 256 bytes apart as copies place them.
    let mut pattern = vec![0u8; 1024];
    for row in 0..4 {
        for b in 0..4 {
            pattern[row * 256 + b] = (1 + row * 4 + b) as u8;
        }
    }
    let (upload, data) = host.upload_buffer(1024).unwrap();
    // SAFETY: the buffer's mapping, 1024 bytes.
    unsafe { std::ptr::copy_nonoverlapping(pattern.as_ptr(), data, 1024) };
    let readback_heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_READBACK,
        ..Default::default()
    };
    let readback_desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        // Room for the rows as the host places them (512 bytes apart
        // for the stencil plane on NVIDIA, not 256).
        Width: 4096,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut readback: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a readback buffer.
    unsafe {
        host.device
            .CreateCommittedResource(
                &readback_heap,
                D3D12_HEAP_FLAG_NONE,
                &readback_desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut readback,
            )
            .unwrap();
    }
    let readback = readback.unwrap();
    // How the host lays the stencil plane (subresource 1) out in a buffer.
    let mut plane = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    // SAFETY: a plain query writing one footprint.
    unsafe {
        host.device
            .GetCopyableFootprints(&d, 1, 1, 0, Some(&mut plane), None, None, None);
    }
    let pattern_rows = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
        Offset: 0,
        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
            Format: DXGI_FORMAT(60),
            Width: 4,
            Height: 4,
            Depth: 1,
            RowPitch: 256,
        },
    };

    // A subresource of a texture; rows of a buffer.
    let whole = |texture: &ID3D12Resource, index: u32| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a borrowed pointer the location never releases.
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            SubresourceIndex: index,
        },
    };
    let rows = |buffer: &ID3D12Resource, placed: D3D12_PLACED_SUBRESOURCE_FOOTPRINT| {
        D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as above.
            pResource: unsafe { std::mem::transmute_copy(buffer) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: placed,
            },
        }
    };
    let (written, source, dest) = (
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    let moved = crate::host::transition;

    // The pattern into the twin, where a shader would write it.
    let fill = host.new_list().unwrap();
    // SAFETY: an open list and live resources.
    unsafe {
        let l = &fill.list;
        l.ResourceBarrier(&[moved(twin, written, dest)]);
        l.CopyTextureRegion(&whole(twin, 0), 0, 0, 0, &rows(&upload, pattern_rows), None);
        l.ResourceBarrier(&[moved(twin, dest, written)]);
    }
    fill.close();
    host.execute(&[&fill]);

    // A list in which a shader writes the twin: closing it copies the
    // twin into the stencil plane.
    let list = host.new_list().unwrap();
    assert!(list.twin_use(depth, true, true));
    list.twins_written();
    list.close();
    host.execute(&[&list]);

    // The stencil plane read back from the state the list left it in.
    let state = host_copy(depth).unwrap().state.load(Relaxed);
    let state = D3D12_RESOURCE_STATES(state as i32);
    let back = host.new_list().unwrap();
    // SAFETY: an open list and live resources; a whole subresource.
    unsafe {
        let l = &back.list;
        l.ResourceBarrier(&[moved(host_depth, state, source)]);
        let (to, from) = (rows(&readback, plane), whole(host_depth, 1));
        l.CopyTextureRegion(&to, 0, 0, 0, &from, None);
        l.ResourceBarrier(&[moved(host_depth, source, state)]);
    }
    back.close();
    host.execute(&[&back]);
    let mut mapped = std::ptr::null_mut();
    // SAFETY: the copies finished (execute waits); the buffer is 4096 bytes.
    let read = unsafe {
        readback
            .Map(
                0,
                Some(&D3D12_RANGE {
                    Begin: 0,
                    End: 4096,
                }),
                Some(&mut mapped),
            )
            .unwrap();
        std::slice::from_raw_parts(mapped.cast::<u8>(), 4096)
    };
    let pitch = plane.Footprint.RowPitch as usize;
    for row in 0..4 {
        let (at, from) = (row * pitch, row * 256);
        assert_eq!(read[at..at + 4], pattern[from..from + 4], "row {row}");
    }
}

/// The depth plane of a depth-stencil texture is drawn from the plane's
/// twin when the list that wrote the twin closes: class numbers are put
/// into the twin of a texture in the console's 16-bit depth-stencil
/// format, and draws with the depth test "equal" at the depth the
/// title's lighting computes for a class (the number times the float
/// nearest 1/65535) then cover the texels of that class and no other.
#[cfg(windows)]
#[test]
fn a_depth_planes_twin_is_drawn_into_the_plane() {
    use std::sync::atomic::Ordering::Relaxed;
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
    use windows::core::s;
    let Some(host) = crate::host::host() else {
        return; // no host GPU here
    };
    let null = std::ptr::null();
    const DEPTH_WRITE: u32 = 0x10;
    let desc = ResourceDesc {
        flags: 6,
        ..texture(4, 4, 118, 1)
    };
    let mut depth = null;
    assert_eq!(
        create_committed(
            null,
            &PROPERTIES,
            0,
            &desc,
            DEPTH_WRITE,
            null.cast(),
            &RESOURCE_IIDS[0],
            &mut depth
        ),
        S_OK
    );
    let host_depth = host_resource(depth).unwrap();
    let Some(plane) = twin_plane_resource(depth) else {
        return; // these twins are turned off
    };
    // SAFETY: live resources.
    let (d, t) = unsafe { (host_depth.GetDesc(), plane.GetDesc()) };
    // R24G8 typeless with depth, R16 typeless with unordered access.
    assert_eq!((d.Format.0, d.Flags.0), (44, 2));
    assert_eq!((t.Format.0, t.Flags.0), (53, 4));

    // Four rows of four class numbers (16 bits each), 256 bytes apart
    // as copies place them. 128 and 129 are the classes whose 24-bit
    // depth lies nearest a half step.
    const CLASSES: [u16; 16] = [
        8, 65, 128, 129, 65, 8, 129, 128, 0, 255, 65, 64, 129, 130, 8, 65,
    ];
    let mut pattern = vec![0u8; 1024];
    for (i, class) in CLASSES.into_iter().enumerate() {
        let at = i / 4 * 256 + i % 4 * 2;
        pattern[at..at + 2].copy_from_slice(&class.to_le_bytes());
    }
    let (upload, data) = host.upload_buffer(1024).unwrap();
    // SAFETY: the buffer's mapping, 1024 bytes.
    unsafe { std::ptr::copy_nonoverlapping(pattern.as_ptr(), data, 1024) };
    let buffer = |kind: D3D12_HEAP_TYPE, state: D3D12_RESOURCE_STATES| {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: kind,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 1024,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a buffer.
        unsafe {
            host.device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    state,
                    None,
                    &mut made,
                )
                .unwrap();
        }
        made.unwrap()
    };
    let readback = buffer(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
    // The colour target the draws cover: 4x4, 8 bits a texel.
    let target = {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 4,
            Height: 4,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT(61),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a texture.
        unsafe {
            host.device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    None,
                    &mut made,
                )
                .unwrap();
        }
        made.unwrap()
    };
    let rows_of = |format: i32| D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
        Offset: 0,
        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
            Format: DXGI_FORMAT(format),
            Width: 4,
            Height: 4,
            Depth: 1,
            RowPitch: 256,
        },
    };
    // A texture's one subresource; rows of a buffer.
    let whole = |texture: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a borrowed pointer the location never releases.
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            SubresourceIndex: 0,
        },
    };
    let rows = |buffer: &ID3D12Resource, placed: D3D12_PLACED_SUBRESOURCE_FOOTPRINT| {
        D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as above.
            pResource: unsafe { std::mem::transmute_copy(buffer) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: placed,
            },
        }
    };
    let (written, source, dest, tested, drawn) = (
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
        D3D12_RESOURCE_STATE_COPY_DEST,
        D3D12_RESOURCE_STATE_DEPTH_WRITE,
        D3D12_RESOURCE_STATE_RENDER_TARGET,
    );
    let moved = crate::host::transition;

    // The class numbers into the twin, where a shader would write them.
    let fill = host.new_list().unwrap();
    // SAFETY: an open list and live resources.
    unsafe {
        let l = &fill.list;
        l.ResourceBarrier(&[moved(plane, written, dest)]);
        l.CopyTextureRegion(&whole(plane), 0, 0, 0, &rows(&upload, rows_of(53)), None);
        l.ResourceBarrier(&[moved(plane, dest, written)]);
    }
    fill.close();
    host.execute(&[&fill]);

    // A list in which a shader writes the twins: closing it draws the
    // depth plane's twin into the plane.
    let list = host.new_list().unwrap();
    assert!(list.twin_use(depth, true, true));
    list.twins_written();
    list.close();
    host.execute(&[&list]);

    // The draws: a triangle over the target at the depth of a class,
    // as the title's lighting places its rectangles.
    const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants = 1, b0)"
cbuffer Drawn : register(b0) { uint number; };
[RootSignature(RS)]
float4 corner(uint i : SV_VertexID) : SV_Position {
    float z = float(number) * asfloat(0x37800080);
    return float4(float(i & 1) * 4.0 - 1.0, float(i >> 1) * 4.0 - 1.0, z, 1.0);
}
float4 lit() : SV_Target { return 1.0; }
"#;
    let vs = crate::host::compile(SOURCE, s!("corner"), s!("vs_5_1")).unwrap();
    let ps = crate::host::compile(SOURCE, s!("lit"), s!("ps_5_1")).unwrap();
    let code = |bytes: &[u8]| D3D12_SHADER_BYTECODE {
        pShaderBytecode: bytes.as_ptr().cast(),
        BytecodeLength: bytes.len(),
    };
    let mut blend = D3D12_BLEND_DESC::default();
    blend.RenderTarget[0].RenderTargetWriteMask = 0xf;
    let mut formats = [DXGI_FORMAT(0); 8];
    formats[0] = DXGI_FORMAT(61);
    // SAFETY: plain creation; the description points at live data.
    let (signature, pipeline) = unsafe {
        let signature: ID3D12RootSignature =
            host.device.CreateRootSignature(0, &vs[..]).unwrap();
        let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&signature),
            VS: code(&vs[..]),
            PS: code(&ps[..]),
            BlendState: blend,
            SampleMask: u32::MAX,
            RasterizerState: D3D12_RASTERIZER_DESC {
                FillMode: D3D12_FILL_MODE_SOLID,
                CullMode: D3D12_CULL_MODE_NONE,
                DepthClipEnable: true.into(),
                ..Default::default()
            },
            // As the title's lighting: test "equal", nothing written.
            DepthStencilState: D3D12_DEPTH_STENCIL_DESC {
                DepthEnable: true.into(),
                DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ZERO,
                DepthFunc: D3D12_COMPARISON_FUNC_EQUAL,
                ..Default::default()
            },
            PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            NumRenderTargets: 1,
            RTVFormats: formats,
            DSVFormat: DXGI_FORMAT(45),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            ..Default::default()
        };
        let pipeline: ID3D12PipelineState =
            host.device.CreateGraphicsPipelineState(&desc).unwrap();
        (signature, pipeline)
    };
    let state = host_copy(depth).unwrap().state.load(Relaxed);
    let state = D3D12_RESOURCE_STATES(state as i32);
    let colour = host.rtv(Some(&target), None);
    let depth_view = host.dsv(
        host_depth,
        Some(&D3D12_DEPTH_STENCIL_VIEW_DESC {
            Format: DXGI_FORMAT(45),
            ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2D,
            ..Default::default()
        }),
    );
    let back = host.new_list().unwrap();
    // SAFETY: an open list and live resources and views.
    unsafe {
        let l = &back.list;
        if state != tested {
            l.ResourceBarrier(&[moved(host_depth, state, tested)]);
        }
        l.ClearRenderTargetView(colour, &[0.0; 4], None);
        l.SetGraphicsRootSignature(&signature);
        l.SetPipelineState(&pipeline);
        l.OMSetRenderTargets(1, Some(&colour), false, Some(&depth_view));
        l.RSSetViewports(&[D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: 4.0,
            Height: 4.0,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        }]);
        l.RSSetScissorRects(&[RECT {
            left: 0,
            top: 0,
            right: 4,
            bottom: 4,
        }]);
        l.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY(4));
        // Classes 65 and 129 are drawn; the others are not.
        for class in [65u32, 129] {
            l.SetGraphicsRoot32BitConstant(0, class, 0);
            l.DrawInstanced(3, 1, 0, 0);
        }
        l.ResourceBarrier(&[moved(&target, drawn, source)]);
        let (to, from) = (rows(&readback, rows_of(61)), whole(&target));
        l.CopyTextureRegion(&to, 0, 0, 0, &from, None);
    }
    back.close();
    host.execute(&[&back]);
    let mut mapped = std::ptr::null_mut();
    // SAFETY: the copy finished (execute waits); the buffer is 1024 bytes.
    let read = unsafe {
        readback
            .Map(
                0,
                Some(&D3D12_RANGE {
                    Begin: 0,
                    End: 1024,
                }),
                Some(&mut mapped),
            )
            .unwrap();
        std::slice::from_raw_parts(mapped.cast::<u8>(), 1024)
    };
    for (i, class) in CLASSES.into_iter().enumerate() {
        let covered = read[i / 4 * 256 + i % 4] != 0;
        let drawn = matches!(class, 65 | 129);
        assert_eq!(covered, drawn, "texel {i}, class {class}");
    }
}

#[test]
fn committed_and_placed_resources_map_at_their_gpu_address() {
    let null = std::ptr::null();
    let mut committed = null;
    let hr = create_committed(
        null,
        &PROPERTIES,
        0,
        &buffer(256),
        0,
        null.cast(),
        &RESOURCE_IIDS[0],
        &mut committed,
    );
    assert_eq!(hr, S_OK);
    let mut data = std::ptr::null_mut();
    assert_eq!(
        slot::<Map>(committed, 0x40)(committed, 0, null.cast(), &mut data),
        S_OK
    );
    assert_eq!(slot::<Address>(committed, 0x58)(committed), data as u64);
    // SAFETY: the buffer is at least 256 zeroed bytes.
    assert_eq!(unsafe { *data.add(255) }, 0);
    assert_eq!(slot::<Release>(committed, 0x10)(committed), 0);

    let heap = heap(4 * KIB_64);
    let place = |offset, desc: &ResourceDesc, out: &mut This| {
        create_placed(
            null,
            heap,
            offset,
            desc,
            0,
            null.cast(),
            &RESOURCE_IIDS[0],
            out,
        )
    };
    let mut placed = null;
    assert_eq!(place(KIB_64, &buffer(KIB_64), &mut placed), S_OK);
    // SAFETY: a heap we made.
    let base = unsafe { (*heap.cast::<Heap>()).memory.ptr.as_ptr() } as u64;
    assert_eq!(slot::<Address>(placed, 0x58)(placed), base + KIB_64);
    let mut other = null;
    assert_eq!(
        place(4 * KIB_64, &buffer(1), &mut other),
        E_INVALIDARG,
        "past the end"
    );
    assert_eq!(
        place(100, &buffer(1), &mut other),
        E_INVALIDARG,
        "misaligned"
    );
    // The resource keeps the heap alive.
    assert_eq!(slot::<Release>(heap, 0x10)(heap), 1);
    assert_eq!(slot::<Release>(placed, 0x10)(placed), 0);
}

#[test]
fn texture_floor_scales_with_vram_budget() {
    const GIB: u64 = 1 << 30;
    assert_eq!(texture_floor_bytes(None), 2 * GIB);
    assert_eq!(texture_floor_bytes(Some(4 * GIB)), GIB);
    assert_eq!(texture_floor_bytes(Some(6 * GIB)), 6 * GIB / 4);
    assert_eq!(texture_floor_bytes(Some(8 * GIB)), 2 * GIB);
    assert_eq!(texture_floor_bytes(Some(12 * GIB)), 2 * GIB);
    assert_eq!(texture_floor_bytes(Some(24 * GIB)), 2 * GIB);
    assert_eq!(texture_floor_bytes(Some(32 * GIB)), 2 * GIB);
}

/// An 8 GB card keeps 15 % of its budget for render targets not made
/// yet, not the 3,072 MB of a 12 GB card (44 % of its budget); cards of
/// 12 GB and more, the switch off and an asked size are as before.
#[test]
fn targets_room_is_a_share_of_a_small_cards_budget() {
    const MIB: u64 = 1 << 20;
    // An 8 GB card's budget, held lower with VICTORY_CARD_BUDGET_MB=7000.
    assert_eq!(targets_room_most(Some(7000 * MIB), None, true), 1050 * MIB);
    // Not small (the RTX 4070 SUPER's 11,229 MB) or the switch off.
    assert_eq!(targets_room_most(Some(11229 * MIB), None, false), 3072 * MIB);
    assert_eq!(targets_room_most(Some(7000 * MIB), None, false), 3072 * MIB);
    assert_eq!(targets_room_most(None, None, true), 3072 * MIB);
    // Asked: as asked, at most 8,192 MB, on any card.
    assert_eq!(targets_room_most(Some(7000 * MIB), Some(512), true), 512 * MIB);
    assert_eq!(targets_room_most(Some(7000 * MIB), Some(0), true), 0);
    assert_eq!(targets_room_most(None, Some(10_000), false), 8192 * MIB);
}

/// The texture queue's line: the budget less 768 MiB or 5 %, never under
/// 90 % of it.
#[test]
fn room_line_follows_the_budget() {
    const MIB: u64 = 1 << 20;
    // 10,600 MB: 768 MiB free (92.8 %), not 1,060 MB.
    assert_eq!(line_for(10_600 * MIB), 9_832 * MIB);
    // 24 GB: 5 % free.
    assert_eq!(line_for(24_000 * MIB), 22_800 * MIB);
    // 6 GB: 90 % (768 MiB would be more than a tenth).
    assert_eq!(line_for(6_000 * MIB), 6_000 * MIB / 100 * 90);
    assert_eq!(line_for(0), 0);
}

/// The room kept for render targets goes once the world's targets are
/// made and have stopped growing, and comes back when they grow again.
#[test]
fn room_for_targets_is_given_up_once_they_settle() {
    const MIB: u64 = 1 << 20;
    let most = 3072 * MIB;
    // Before the world: kept, however long.
    assert_eq!(targets_kept(most, 652 * MIB, 60_000, 20_000), 2420 * MIB);
    // The world's first frames: still growing.
    assert_eq!(targets_kept(most, 2083 * MIB, 5_000, 20_000), 989 * MIB);
    // Settled: nothing kept.
    assert_eq!(targets_kept(most, 2432 * MIB, 20_000, 20_000), 0);
    // `VICTORY_CARD_ROOM_FOR_TARGETS_SETTLE_MS=0`: kept as before.
    assert_eq!(targets_kept(most, 2432 * MIB, 600_000, 0), 640 * MIB);

    // Growth of 64 MiB restarts the clock; less does not.
    assert_eq!(targets_seen(2000 * MIB, 1_000, 2050 * MIB, 9_000), (2000 * MIB, 1_000));
    assert_eq!(targets_seen(2000 * MIB, 1_000, 2064 * MIB, 9_000), (2064 * MIB, 9_000));
    // A fall lowers the record without restarting it, so growing back
    // counts as growth.
    let (last, since) = targets_seen(2400 * MIB, 1_000, 1000 * MIB, 9_000);
    assert_eq!((last, since), (1000 * MIB, 1_000));
    assert_eq!(targets_seen(last, since, 2400 * MIB, 30_000), (2400 * MIB, 30_000));
}

/// Successful lookups are reused by key, misses are never remembered,
/// and the thread-local map never grows past its configured bound.
#[cfg(windows)]
#[test]
fn placed_texture_thread_cache_preserves_hits_misses_and_bound() {
    let mut cache = TextureAtCache::new(2);
    let mut key = [0u32; 14];
    key[0] = 3;
    let same_key = placed_desc_key(&key);
    let mut other_filler = key;
    other_filler[1] = 0x1234;
    other_filler[13] = 0x5678;
    assert_eq!(same_key, placed_desc_key(&other_filler));

    let calls = std::cell::Cell::new(0);
    let lookup = |_: u64, _: &[u32; 14]| {
        calls.set(calls.get() + 1);
        Some(0x1000usize)
    };
    assert_eq!(cache.get_or_insert_with(1, same_key, lookup), Some(0x1000));
    assert_eq!(cache.get_or_insert_with(1, placed_desc_key(&other_filler), lookup), Some(0x1000));
    assert_eq!(calls.get(), 1, "canonical repeat must not take the registry lock");

    assert_eq!(cache.get_or_insert_with(2, same_key, |_, _| None), None);
    assert!(!cache.entries.contains_key(&(2, same_key)), "failed creations cannot be cached");
    assert_eq!(cache.get_or_insert_with(2, same_key, |_, _| Some(0x2000)), Some(0x2000));
    assert_eq!(cache.entries.len(), 2);
    assert_eq!(cache.get_or_insert_with(3, same_key, |_, _| Some(0x3000)), Some(0x3000));
    assert_eq!(cache.entries.len(), 1, "bounded cache must discard its previous generation");
    assert_eq!(cache.get_or_insert_with(1, same_key, lookup), Some(0x1000));
    assert_eq!(calls.get(), 2, "evicted entry must reconsult the registry");

    // The production function must never create or cache a buffer as a
    // placed texture, irrespective of the feature flag or an active GPU.
    let mut buffer = [0u32; 14];
    buffer[0] = BUFFER;
    assert_eq!(texture_at(0, &buffer), None);
    assert_eq!(texture_at(0, &buffer), None);
    assert!(!PLACED_TEXTURES.read().unwrap_or_else(|e| e.into_inner()).contains_key(&(0, placed_desc_key(&buffer))));
}

/// A placed texture viewed from a later level has a host copy of that
/// and the smaller levels; a view from an earlier one gets another.
#[cfg(windows)]
#[test]
fn a_placed_texture_is_kept_from_the_level_viewed() {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
    if crate::host::host().is_none() || !held_only() {
        return;
    }
    // 256x256 BC7, nine levels, 4 KiB blocks.
    let desc = [3u32, 0, 0, 0, 256, 0, 256, 0x9_0001, 98, 1, 0, 0x105, 0, 0];
    let whole = placed_bytes(&desc).unwrap();
    let part = placed_bytes_from(&desc, 2).unwrap();
    assert!(part * 8 < whole, "{part} of {whole}");
    assert_eq!(placed_bytes_from(&desc, 0), Some(whole));
    // SAFETY: memory of our own that stays.
    let at = unsafe { VirtualAlloc(std::ptr::null(), whole as usize, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
    let texture = texture_at(at as u64, &desc).unwrap();
    // The real registry returns the identical resource on a second lookup,
    // with or without the optional thread-local fast path.
    assert_eq!(texture_at(at as u64, &desc), Some(texture));
    assert_eq!(
        PLACED_TEXTURES.read().unwrap_or_else(|e| e.into_inner()).get(&(at as u64, placed_desc_key(&desc))).copied(),
        Some(texture as usize)
    );
    want_level(texture, 2);
    let copy = host_copy(texture).unwrap();
    // SAFETY: a live texture.
    let d = unsafe { copy.texture.GetDesc() };
    assert_eq!((copy.base, d.Width, d.Height, d.MipLevels), (2, 64, 64, 7));
    want_level(texture, 5);
    assert_eq!(host_copy(texture).unwrap().serial, copy.serial);
    want_level(texture, 0);
    let more = host_copy(texture).unwrap();
    // SAFETY: as above.
    let d = unsafe { more.texture.GetDesc() };
    assert_eq!((more.base, d.Width, d.MipLevels), (0, 256, 9));
    assert!(more.serial != copy.serial && more.grown.load(std::sync::atomic::Ordering::Relaxed));
}

/// A half float's value.
fn half(h: u16) -> f32 {
    let (e, m) = (i32::from(h >> 10 & 0x1f), f32::from(h & 0x3ff));
    let v = if e == 0 { m * 2f32.powi(-24) } else { (1.0 + m / 1024.0) * 2f32.powi(e - 15) };
    if h & 0x8000 != 0 { -v } else { v }
}

#[test]
fn console_floats_widen_to_the_same_half_values() {
    // Every 10-bit value of both formats, against their definition:
    // e exponent bits (bias 2^(e-1) - 1) over 10 - e mantissa bits.
    for (format, exponent_bits) in [(116, 3), (117, 4)] {
        let mantissa_bits = 10 - exponent_bits;
        let bias = (1 << (exponent_bits - 1)) - 1;
        for v in 0..1024u32 {
            let (e, m) = ((v >> mantissa_bits) as i32, (v & ((1 << mantissa_bits) - 1)) as f32);
            let scale = 2f32.powi(mantissa_bits);
            let want = if e == 0 { m / scale * 2f32.powi(1 - bias) } else { (1.0 + m / scale) * 2f32.powi(e - bias) };
            // In each colour channel, alpha 3.
            for c in 0..3 {
                let wide = widen_texel(format, v << (10 * c) | 3 << 30);
                assert_eq!(half((wide >> (16 * c)) as u16), want, "format {format} value {v:#x} channel {c}");
                assert_eq!(half((wide >> 48) as u16), 1.0);
            }
        }
    }
    // 1/3 and 2/3 as the nearest halves.
    let alphas = [0.0, 0.25 + 341.0 / 4096.0, 0.5 + 341.0 / 2048.0, 1.0];
    for (a, want) in alphas.iter().enumerate() {
        assert_eq!(half((widen_texel(116, (a as u32) << 30) >> 48) as u16), *want);
    }
}

#[test]
fn console_signed_colour_and_two_channel_formats_widen() {
    let snorm = |wide: u64, c: u32| (wide >> (16 * c)) as u16 as i16;
    // -512 and -511 are both -1, 511 is 1; alpha 1 is 1, 2 and 3 are -1.
    let t = 0x200 | 0x201 << 10 | 0x1ff << 20 | 1 << 30;
    let wide = widen_texel(189, t);
    assert_eq!([snorm(wide, 0), snorm(wide, 1), snorm(wide, 2), snorm(wide, 3)], [-32767, -32767, 32767, 32767]);
    let wide = widen_texel(189, 1 | 2 << 30);
    assert_eq!((snorm(wide, 0), snorm(wide, 3)), ((32767.0f32 / 511.0).round() as i16, -32767));
    assert_eq!(snorm(widen_texel(189, 3 << 30), 3), -32767);
    // R in the low four bits; each level times 17 is the same fraction.
    assert_eq!(widen_texel(190, 0xa5), 0xaa55);
    assert_eq!(widen_texel(190, 0x0f), 0x00ff);
}

#[test]
fn texels_widen_in_place_row_by_row() {
    // 3 texels of R4G4 a row, 2 rows of 8 bytes, 2 slices: each row's
    // first 3 bytes widen into its first 6, the rest stays.
    let mut linear = [0u8; 32];
    for line in 0..4 {
        linear[line * 8..line * 8 + 3].copy_from_slice(&[0x10 + line as u8, 0x21, 0x32]);
        linear[line * 8 + 6..line * 8 + 8].copy_from_slice(&[0xee, 0xee]);
    }
    widen_texels(190, &mut linear, 8, 3, 2, 2);
    for line in 0..4 {
        let r = 17 * line as u8;
        assert_eq!(&linear[line * 8..line * 8 + 8], &[r, 17, 17, 34, 34, 51, 0xee, 0xee], "row {line}");
    }
    // A pitch too small for the wider texels: left as it is.
    let mut short = [1u8; 8];
    widen_texels(116, &mut short, 8, 2, 1, 1);
    assert_eq!(short, [1; 8]);
    // Formats without a conversion: left as they are.
    widen_texels(191, &mut short, 8, 2, 1, 1);
    assert_eq!(short, [1; 8]);
}

/// A read back lands the rows its copy wrote and leaves every other byte of
/// the title's footprint as it was: a box or a smaller mip, at a corner, in a
/// volume and in blocks (constructed sizes).
#[test]
fn a_read_back_lands_only_what_the_copy_wrote() {
    // 8x4x2 RGBA8 pitched 64: 2x2x1 texels at (6, 1, 1).
    let footprint = PlacedFootprint { offset: 0, format: 28, width: 8, height: 4, depth: 2, row_pitch: 64 };
    let (ours, size, rows) = footprint.host_rows([6, 1, 1], [2, 2, 1]).unwrap();
    assert_eq!((ours.width, ours.height, ours.depth, ours.row_pitch, size), (2, 2, 1, 256, 512));
    assert_eq!(rows.row, 8);
    assert_eq!(rows.offsets().collect::<Vec<_>>(), [(0, 344), (256, 408)]);
    assert_eq!(rows.range(0x1000), (0x1000 + 344, 0x1000 + 416));
    assert!(rows.range(0).1 as u64 <= footprint.bytes().unwrap());
    // Past a side, or nothing.
    for (corner, size) in [([7, 0, 0], [2, 1, 1]), ([0, 3, 0], [1, 2, 1]), ([0, 0, 1], [1, 1, 2]), ([0, 0, 0], [0, 1, 1])] {
        assert!(footprint.host_rows(corner, size).is_none(), "{corner:?} {size:?}");
    }
    // BC1: blocks of 4 texels and 8 bytes; the size is in blocks.
    let footprint = PlacedFootprint { offset: 0, format: 71, width: 16, height: 12, depth: 1, row_pitch: 48 };
    let (ours, _, rows) = footprint.host_rows([4, 4, 0], [2, 2, 1]).unwrap();
    assert_eq!((ours.width, ours.height), (8, 8));
    assert_eq!(rows.offsets().collect::<Vec<_>>(), [(0, 56), (256, 104)]);
    assert!(footprint.host_rows([2, 4, 0], [1, 1, 1]).is_none());
}
