//! The picture's way out: the title's planes composed or copied into the swap chain's buffer and
//! presented (`Host::present_planes_with`), and the swap chain made for it.

use super::*;

/// VICTORY_VSYNC=1: wait for the display refresh on native swap chains.
/// SDK frame generation owns the cadence on its proxies; leave them unchanged.
/// Adapted from clancy-larp 4daf60b7. Unlike that fork, our chains do not request tearing.
pub(super) fn present_interval() -> u32 {
    static ASKED: OnceLock<bool> = OnceLock::new();
    let asked = *ASKED.get_or_init(|| crate::switch::on("VICTORY_VSYNC"));
    crate::present_backend::active_backend().present_interval(asked)
}

/// Both Streamline callers must accept OFF before old swap-chain buffers go.
fn resize_allowed(fg_off: bool, streamline_off: bool) -> bool {
    fg_off && streamline_off
}

/// Takes DXGI's own Alt+Enter away from `hwnd` on the swap chain's parent
/// factory (the one DXGI asks), with the factory that made it as the
/// fallback. A flip-model chain that DXGI switches to exclusive full screen
/// behind the title's back can present nothing, and the title handles its
/// own window. The branches that make a plain chain (no XeSS SDK, a failed
/// Streamline proxy, `present_hooked`) lacked this; from VODKA 30e05ef
/// (GPL-3.0-or-later), the fullscreen-leave part not taken (nothing here
/// enters full screen once the association is set). Always on.
fn no_alt_enter(chain: &IDXGISwapChain3, made_by: &IDXGIFactory2, hwnd: HWND) {
    // SAFETY: plain DXGI calls on our own swap chain and window.
    unsafe {
        let _ = match chain.GetParent::<IDXGIFactory1>() {
            Ok(parent) => parent.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER),
            Err(_) => made_by.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER),
        };
    }
}

/// A swap chain cannot display frames after its HWND has been destroyed.
fn window_alive(hwnd: HWND) -> bool {
    // SAFETY: IsWindow only inspects the supplied handle.
    unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(hwnd)) }.as_bool()
}

/// Record a failed Present with its frame and calling route. Returns whether
/// the call succeeded; device-removal diagnostics stay on existing paths
/// because callers hold host locks.
pub(super) fn note_present_result(frame: u64, route: &'static str, result: windows::core::HRESULT) -> bool {
    let Some(hresult) = present_failure_code(result) else { return true };
    tracing::error!(
        id = "E-GPU-HOST-PRESENT-FAILED",
        frame,
        route,
        hresult = format_args!("{hresult:#010x}"),
        category = present_error_category(hresult),
        "swap chain Present failed"
    );
    false
}

fn present_failure_code(result: windows::core::HRESULT) -> Option<u32> {
    // IDXGISwapChain3::Present returns the raw HRESULT in windows 0.62,
    // not Result<()>. The high bit is set for a failed HRESULT.
    let code = result.0 as u32;
    (code & 0x8000_0000 != 0).then_some(code)
}

fn present_error_category(hresult: u32) -> &'static str {
    match hresult {
        0x887a0005 => "device_removed",
        0x887a0006 => "device_hung",
        0x887a0007 => "device_reset",
        0x887a0020 => "driver_internal_error",
        _ => "other",
    }
}

impl Host {
    /// Shows `texture`, which is in `state` (a host state) and stays in it,
    /// as frame `frame` (saved if captures are on). `None` if nothing was
    /// shown; else, in diagnostics builds, whether the frame was black.
    #[allow(dead_code)]
    pub(crate) fn present(&self, texture: &ID3D12Resource, state: u32, frame: u64) -> Option<bool> {
        self.present_planes(texture, state, None, frame)
    }

    /// Shows `texture`, optionally alpha-compositing a second `overlay` plane
    /// over it (Series S two-plane presentation), and returns them to their states.
    /// The planes' colour spaces are not known on this way in
    /// ([`Host::present_planes_with`] takes them).
    pub(crate) fn present_planes(
        &self,
        texture: &ID3D12Resource,
        state: u32,
        overlay: Option<(&ID3D12Resource, u32)>,
        frame: u64,
    ) -> Option<bool> {
        self.present_planes_with(texture, state, overlay, [crate::hdr::UNKNOWN_SPACE; 2], frame)
    }

    /// [`Host::present_planes`] with the colour space the title gave each
    /// plane (`spaces`: the console's value for the base plane and the
    /// overlay, or `hdr::UNKNOWN_SPACE`). They only matter with `VICTORY_HDR`:
    /// then the swap chain is HDR10 and every plane but a single one that is
    /// already PQ goes through the composer. Saved frames are not written in
    /// that mode (`capture` refuses frames that are not 8-bit).
    pub(crate) fn present_planes_with(
        &self,
        texture: &ID3D12Resource,
        state: u32,
        overlay: Option<(&ID3D12Resource, u32)>,
        spaces: [u32; 2],
        frame: u64,
    ) -> Option<bool> {
        // SAFETY: a live resource.
        let desc = unsafe { texture.GetDesc() };
        // SAFETY: a live overlay resource.
        let over_desc = overlay.map(|(over, _)| unsafe { over.GetDesc() });
        let planes = overlay.and_then(|(over, over_state)| {
            Some((
                over,
                D3D12_RESOURCE_STATES(over_state as i32),
                crate::compose::view(&desc)?,
                crate::compose::view(over_desc.as_ref()?)?,
            ))
        });
        // HDR10 output (`VICTORY_HDR`, off by default): the swap chain is
        // R10G10B10A2 whatever the planes are, and anything that is not a
        // single plane already in PQ is converted by the composer.
        let hdr = crate::hdr::active();
        let over_format = over_desc.as_ref().map_or(desc.Format, |d| d.Format);
        if crate::hdr::asked() {
            crate::hdr::note_planes(1 + overlay.is_some() as u32, spaces, [desc.Format, over_format]);
        }
        let base_space = crate::hdr::plane_space(spaces[0], desc.Format);
        let over_space = crate::hdr::plane_space(spaces[1], over_format);
        let hdr_compose = hdr && !(overlay.is_none() && crate::hdr::passthrough(base_space, desc.Format));
        // The base plane's view when it is converted alone (no overlay).
        // (also when only the overlay's view failed: the title's frame still shows)
        let single = if hdr_compose && planes.is_none() {
            crate::compose::view(&desc)
        } else {
            None
        };
        if hdr_compose && planes.is_none() && single.is_none() {
            // a plain copy of an unrelated format into the HDR10 buffer would be invalid
            static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !WARNED.swap(true, Ordering::Relaxed) {
                tracing::warn!(
                    format = desc.Format.0,
                    overlay_format = over_format.0,
                    id = "E-GPU-HOST-HDR10-OUTPUT-CANNOT-CONVERT",
                    "HDR10 output cannot convert these planes; nothing shown"
                );
            }
            return None;
        }
        // (overlay if any, base view, overlay view): what the composer is given.
        // (a lone plane too, where the swap chain is the screen's: it is scaled to it.)
        let screen = if hdr { None } else { screen::screen_swap() };
        let compose_in = match planes {
            Some((over, over_state, base_fmt, over_fmt)) => Some((Some((over, over_state)), base_fmt, over_fmt)),
            None => single.or_else(|| screen.and_then(|_| crate::compose::view(&desc))).map(|base_fmt| (None, base_fmt, base_fmt)),
        };
        let screen = screen.filter(|_| compose_in.is_some());
        let format = if hdr {
            DXGI_FORMAT_R10G10B10A2_UNORM
        } else if planes.is_some() || screen.is_some() {
            DXGI_FORMAT_R8G8B8A8_UNORM
        } else {
            let Some(format) = swap_format(desc.Format) else {
                tracing::warn!(format = desc.Format.0, id = "E-GPU-HOST-CANNOT-PRESENT-FORMAT", "cannot present this format");
                return None;
            };
            format
        };
        let picture = (desc.Width as u32, desc.Height);
        let (width, height) = screen.unwrap_or(picture);
        let mut presenter = self.presenter.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = presenter.as_mut()
            && !window_alive(p.hwnd)
        {
            // The title may destroy its first window and create another.
            // Retire in-flight Presents and turn both FG paths off before
            // releasing the old window's swap chain and back buffers.
            let fg_off = crate::fg::resizing();
            settle_now(WHY_SYNC);
            send_thread::wait_presented();
            let streamline_off = crate::streamline::resizing();
            if !resize_allowed(fg_off, streamline_off) {
                return None;
            }
            // The queues are drained. A failed XeSS OFF operation latches
            // native fallback; it must not prevent replacing a dead window.
            if let Some(session) = p.xess.as_mut() {
                crate::frame::xess_adaptive_reset();
                let _ = session.resizing();
            }
            tracing::warn!(
                frame,
                hwnd = format_args!("{:p}", p.hwnd.0),
                "swap chain's window was destroyed; creating one for the current title window"
            );
            *presenter = None;
        }
        if presenter.is_none() {
            *presenter = match self.presenter(width, height, format) {
                Ok(p) => Some(p),
                Err(e) => {
                    tracing::warn!(error = %e, id = "E-GPU-HOST-SWAP-CHAIN", "no swap chain");
                    return None;
                }
            };
        }
        let state_u32 = state;
        let p = presenter.as_mut()?;
        if compose_in.is_some() && p.composer.is_none() {
            match crate::compose::Composer::new(self, format) {
                Ok(c) => p.composer = Some(c),
                Err(e) => {
                    tracing::warn!(error = %e, id = "E-GPU-HOST-TWO-PLANE-COMPOSER-MADE", "two-plane composer not made; showing base plane only");
                    drop(presenter);
                    // a lone plane that must be converted has no plainer way to be shown
                    overlay?;
                    return self.present_planes_with(texture, state_u32, None, spaces, frame);
                }
            }
        }
        if (p.width, p.height, p.format) != (width, height, format) {
            // Frame generation is off while the buffers are made again.
            let fg_off = crate::fg::resizing();
            // Presents sent ahead hold back buffers until they have run.
            settle_now(WHY_SYNC);
            // (And a Present queued on the send thread, which settling does not wait for.)
            send_thread::wait_presented();
            // (And what the frame pacer holds or copies into the buffers.)
            if let Some(pace) = &p.pace {
                pace.flush();
            }
            let streamline_off = crate::streamline::resizing();
            if !resize_allowed(fg_off, streamline_off) {
                return None;
            }
            // XeSS history and its internal allocations are tied to the
            // output size/format. Recreate the whole proxy after releasing
            // all references, rather than carrying tags into a new size.
            if p.xess.is_some() {
                crate::frame::xess_adaptive_reset();
                if let Some(session) = p.xess.as_mut() {
                    let _ = session.resizing();
                }
                *presenter = None;
                drop(presenter);
                return self.present_planes_with(texture, state_u32, overlay, spaces, frame);
            }
            // SAFETY: no back buffer is held; every submission was waited for.
            let resized = unsafe {
                p.swap_chain
                    .ResizeBuffers(BUFFERS, width, height, format, DXGI_SWAP_CHAIN_FLAG(0))
            };
            match resized {
                Ok(()) => {
                    if p.format != format {
                        p.composer = None;
                    }
                    (p.width, p.height, p.format) = (width, height, format);
                    // a format change may reset the colour space on some drivers (a guess); setting it again is cheap
                    if hdr {
                        crate::hdr::set_swap_chain(&p.swap_chain);
                    }
                    tracing::info!(
                        width,
                        height,
                        format = format.0,
                        frame,
                        "the swap chain's buffers were made again for another size or format"
                    );
                    self.log_video_memory("right after the swap chain's buffers were made again");
                }
                Err(e) => {
                    tracing::warn!(error = %e, width, height, id = "E-GPU-HOST-SWAP-CHAIN-RESIZED", "swap chain not resized");
                    return None;
                }
            }
        }
        if compose_in.is_some() && p.composer.is_none() {
            match crate::compose::Composer::new(self, format) {
                Ok(c) => p.composer = Some(c),
                Err(e) => {
                    tracing::warn!(error = %e, id = "E-GPU-HOST-TWO-PLANE-COMPOSER-MADE-2", "two-plane composer not made after resize; showing base plane only");
                    drop(presenter);
                    overlay?;
                    return self.present_planes_with(texture, state_u32, None, spaces, frame);
                }
            }
        }
        let state = D3D12_RESOURCE_STATES(state_u32 as i32);
        let mut xess_timing = crate::xess::PresentTiming::new(p.xess.is_some());
        // SAFETY: our swap chain, list and live source texture(s).
        unsafe {
            // With the frame pacer the frame is composed into a picture of its own, in the back
            // buffer's state; the pacer copies it to the back buffer when it presents.
            let (back, picture_of_pacer) = match &p.pace {
                Some(pace) => {
                    let (index, picture) = pace.take(self, width, height, format)?;
                    (picture, Some(index))
                }
                None => {
                    // VICTORY_PRESENT_BEHIND: the index is the one after the last Present.
                    send_thread::wait_presented();
                    let index = p.swap_chain.GetCurrentBackBufferIndex();
                    let Ok(back) = p.swap_chain.GetBuffer::<ID3D12Resource>(index) else {
                        return None;
                    };
                    (back, None)
                }
            };
            xess_timing.mark(0);
            // Sent ahead ([`late_free_present`]) unless the frame is to be
            // read back at once (a saved or listed frame): then a list of
            // its own, one whose last flight has finished or a new one.
            // A photo asked for (`crate::photo`): this frame is read back at once, so it has a list
            // of its own and is waited for, as a saved frame is. One relaxed load when none waits.
            let photo = crate::photo::claim();
            #[cfg(feature = "diagnostics")]
            let read_now = photo.is_some() || crate::capture::wanted(frame) || crate::capture::listed(frame);
            #[cfg(not(feature = "diagnostics"))]
            let read_now = photo.is_some();
            let slot = if late_free_present() && !read_now {
                let finished = FINISHED.load(Ordering::Acquire);
                p.ahead.iter().position(|(_, flown)| *flown <= finished).or_else(|| {
                    let list = self.new_list().ok()?;
                    list.close();
                    p.ahead.push((list, 0));
                    Some(p.ahead.len() - 1)
                })
            } else {
                None
            };
            let copy = match slot {
                Some(i) => &p.ahead[i].0,
                None => &p.copy,
            };
            copy.reset();
            copy.keep(texture);
            let list = &copy.list;
            let mut marks = stamps::probe(list);
            let mut streamline_ui = None;
            let composed = if let Some((over_in, base_fmt, over_fmt)) = compose_in {
                if let Some((over, _)) = over_in {
                    copy.keep(over);
                }
                if let Some(composer) = p.composer.as_mut() {
                    let mut pre = Vec::with_capacity(3);
                    if state != D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE {
                        pre.push(transition(texture, state, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE));
                    }
                    if let Some((over, over_state)) = over_in
                        && over_state != D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE {
                            pre.push(transition(over, over_state, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE));
                        }
                    pre.push(transition(&back, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET));
                    list.ResourceBarrier(&pre);
                    let compose_slot = slot.map_or(0, |i| i + 1);
                    if hdr {
                        crate::hdr::note_composed(base_space, over_space, over_in.is_some());
                    }
                    if let Err(err) = composer.record(
                        self,
                        compose_slot,
                        list,
                        [(texture, base_fmt), (over_in.map_or(texture, |o| o.0), over_fmt)],
                        &back,
                        (width, height),
                        screen.map(|s| screen::fitted(picture, s)),
                        over_in.is_none(),
                        hdr.then(|| crate::hdr::Compose {
                            base: base_space,
                            over: over_space,
                            over_on: over_in.is_some(),
                            paper_nits: crate::hdr::paper_white_nits(),
                        }),
                    ) {
                        copy.close();
                        drop(back);
                        drop(presenter);
                        tracing::warn!(%err, id = "E-GPU-HOST-COULD-RECORD-DISPLAY-COMPOSITE", "could not record display composite; presenting the base plane");
                        overlay?;
                        return self.present_planes_with(texture, state_u32, None, spaces, frame);
                    }
                    stamps::mark(&mut marks, list, crate::flight::P_PRESENT_COMPOSE);
                    // The scene without the interface, and the interface alone, for frame generation.
                    // Not in HDR10 when the planes are converted or blended: they are then not in the
                    // back buffer's colour space, which the guide wants the hudless and interface
                    // tags to be in (the same test as `hdr_blend` below).
                    let planes_in_back_space = !(hdr && (overlay.is_some() || !crate::hdr::passthrough(base_space, desc.Format)));
                    if let Some((over, _)) = over_in.filter(|_| planes_in_back_space) {
                        // VICTORY_FRAME_GEN_UI: an interface plane of another size (2160p on a 1080p
                        // output) is scaled on the card into a back-buffer-sized copy, and that is
                        // tagged. One draw a frame, no CPU copy; SDR only (the HDR composite's colour
                        // space is not the interface plane's).
                        let scaled = (!hdr && crate::fg::wants_ui_copy(frame, [width, height], texture, over))
                            .then(|| composer.record_ui(self, compose_slot, list, (over, over_fmt), (width, height)))
                            .flatten();
                        crate::fg::tag_planes(frame, list, [width, height], texture, scaled.as_ref().unwrap_or(over));
                        if let Some(scaled) = &scaled {
                            copy.keep(scaled);
                        }
                        streamline_ui = scaled;
                    }
                    static ONCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                    if !ONCE.swap(true, Ordering::Relaxed) {
                        tracing::info!(
                            frame,
                            width,
                            height,
                            hdr,
                            base_format = base_fmt.0,
                            overlay_format = over_fmt.0,
                            "{}",
                            if hdr && over_in.is_none() {
                                "display output: converting one plane to HDR10"
                            } else {
                                "display output: compositing two planes (overlay active)"
                            }
                        );
                    }
                    let mut post = Vec::with_capacity(3);
                    if state != D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE {
                        post.push(transition(texture, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, state));
                    }
                    if let Some((over, over_state)) = over_in
                        && over_state != D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE {
                            post.push(transition(over, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, over_state));
                        }
                    post.push(transition(
                        &back,
                        D3D12_RESOURCE_STATE_RENDER_TARGET,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                    ));
                    list.ResourceBarrier(&post);
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if !composed {
                let mut pre = Vec::with_capacity(2);
                if state != D3D12_RESOURCE_STATE_COPY_SOURCE {
                    pre.push(transition(texture, state, D3D12_RESOURCE_STATE_COPY_SOURCE));
                }
                pre.push(transition(
                    &back,
                    D3D12_RESOURCE_STATE_PRESENT,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                ));
                list.ResourceBarrier(&pre);
                list.CopyResource(&back, texture);
            }
            #[cfg(feature = "diagnostics")]
            let capture = crate::capture::wanted(frame)
                .then(|| {
                    if composed {
                        list.ResourceBarrier(&[transition(
                            &back,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                            D3D12_RESOURCE_STATE_COPY_SOURCE,
                        )]);
                        let res = crate::capture::read_back(&self.device, list, &back);
                        list.ResourceBarrier(&[transition(
                            &back,
                            D3D12_RESOURCE_STATE_COPY_SOURCE,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                        )]);
                        res
                    } else {
                        crate::capture::read_back(&self.device, list, texture)
                    }
                })
                .flatten();
            // The photo's frame, before our panel and menu are drawn on it: the card copies the
            // composed back buffer (in the copy-destination state, put back after), or the
            // title's plane (already in the copy-source state), into a buffer made for the photo.
            let photo_frame = photo.is_some().then(|| {
                if composed {
                    list.ResourceBarrier(&[transition(&back, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                    let res = crate::photo::read_back(&self.device, list, &back);
                    list.ResourceBarrier(&[transition(&back, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COPY_DEST)]);
                    res
                } else {
                    crate::photo::read_back(&self.device, list, texture)
                }
            });
            #[cfg(feature = "diagnostics")]
            let probe = if slot.is_some() || composed {
                None
            } else {
                crate::capture::probe(&self.device, list, texture)
            };
            #[cfg(feature = "diagnostics")]
            let watched = if composed {
                None
            } else {
                crate::popwatch::take(&self.device, list, texture)
            };
            p.panel.draw(self, copy, &back, (width, height), format);
            #[cfg(feature = "diagnostics")]
            if crate::indirect::trace::enabled() {
                let marked = p.panel.trace_frame(self, copy, &back, (width, height), format, frame);
                copy.deferred().indirect_trace.present(frame, copy.list.raw() as usize, marked);
            }
            p.menu.draw(self, copy, &back, (width, height), format);
            #[cfg(not(feature = "diagnostics"))]
            let _ = frame;
            if composed {
                list.ResourceBarrier(&[transition(
                    &back,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_PRESENT,
                )]);
            } else {
                let mut post = Vec::with_capacity(2);
                if state != D3D12_RESOURCE_STATE_COPY_SOURCE {
                    post.push(transition(texture, D3D12_RESOURCE_STATE_COPY_SOURCE, state));
                }
                post.push(transition(
                    &back,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_PRESENT,
                ));
                list.ResourceBarrier(&post);
            }
            stamps::mark(&mut marks, list, crate::flight::P_PRESENT_REST);
            // The SDK copies the exact submitted depth/motion and optional
            // UI planes here, on the ordered direct queue. The source states
            // have been restored and their owners stay in this host list.
            let xess_frame = p.xess.as_mut().map(|session| {
                let (id, latency) = crate::frame::xess_present_id(frame);
                session.retain_previous_snapshot(copy);
                let sources = crate::streamline::xess_inputs(frame, copy);
                let hdr_blend = composed && hdr && (overlay.is_some() || !crate::hdr::passthrough(base_space, desc.Format));
                let planes = crate::streamline::Planes {
                    base: (texture, state_u32),
                    overlay: overlay.filter(|_| composed && !hdr_blend),
                    size: [width, height],
                    hdr_blend,
                };
                let eligible = latency && crate::frame::xess_adaptive_allow()
                    && !crate::SETTINGS_MENU_OPEN.load(Ordering::Relaxed);
                if crate::xess::cadence_trace() {
                    tracing::info!(target: "victory_gpu::xess::correlation", frame, id, latency, sources = sources.is_some(), eligible, "present eligibility");
                }
                let inputs = sources.as_ref().filter(|_| eligible).map(|s| s.inputs());
                let hudless = crate::streamline::xess_hudless(copy, &planes, inputs.is_some());
                let tagged = session.tag_frame(frame, id, list, inputs, planes, hudless.as_ref().map(|r| (r, D3D12_RESOURCE_STATE_COPY_DEST.0 as u32)), format);
                (id, tagged)
            });
            xess_timing.mark(1);
            stamps::finish(marks, list);
            copy.close();
            // `flown` is the flight's number, `fenced` the host fence's value behind it.
            let (flown, fenced) = match slot {
                Some(i) => {
                    let (flown, fenced) = self.execute_own_fenced(copy);
                    p.ahead[i].1 = flown;
                    (flown, fenced)
                }
                None => {
                    self.execute(&[copy]);
                    if p.xess.is_some() {
                        copy.release_xess_snapshots();
                    }
                    (0, 0)
                }
            };
            xess_timing.mark(2);
            // (Not sent ahead, so the copy has run.) The files are written on a thread of their own.
            if let Some(claimed) = photo {
                crate::photo::finish(claimed, photo_frame.flatten(), hdr.then(crate::hdr::paper_white_nits));
            }
            #[cfg(feature = "diagnostics")]
            if let Some(taken) = watched {
                crate::popwatch::sent(taken, flown, frame);
            }
            #[cfg(not(feature = "diagnostics"))]
            let _ = flown;
            #[cfg(feature = "diagnostics")]
            if let Some((buffer, footprint)) = capture {
                crate::capture::save_read_back(frame, &buffer, &footprint);
            }
            #[cfg(feature = "diagnostics")]
            crate::replay::record::present(texture, state);
            let mut showing = crate::timeline::span("the host's Present");
            crate::fg::present_start(frame, [width, height], BUFFERS);
            // Frame generation: the frame's markers, constants and tags.
            // Planes we converted or blended are not in the back buffer's
            // colour space, so they must not be tagged (the guide wants the
            // hudless and interface tags in the same space as the back buffer).
            let hdr_blend = composed && hdr && (overlay.is_some() || !crate::hdr::passthrough(base_space, desc.Format));
            if hdr_blend {
                static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                if !SAID.swap(true, Ordering::Relaxed) {
                    tracing::info!(
                        "HDR10 output converts or blends the planes: frame generation reads the composed frame, without the interface tagged"
                    );
                }
            }
            let prepared = crate::streamline::present_begins(
                frame,
                crate::streamline::Planes {
                    base: (texture, state_u32),
                    overlay: streamline_overlay(
                        composed && !hdr_blend,
                        overlay,
                        streamline_ui.as_ref().map(|ui| (ui, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0 as u32)),
                    ),
                    size: [width, height],
                    hdr_blend,
                },
            );
            let streamline_ready = prepared.is_ok();
            let presenting = prepared.ok().flatten();
            // The copy into the back buffer went to the send thread
            // (`VICTORY_SEND_THREAD=1`): Present puts work on the same queue,
            // so it waits until that copy is on the queue. Otherwise the
            // present goes first and the copy then writes a buffer the
            // compositor already holds, and the device is removed
            // (0x887A002B). Streamline's frame generation proxy hid this by
            // presenting on its own queue; DLSS alone or no DLSS did not.
            // VICTORY_PRESENT_BEHIND: the call is queued behind the copy on the send
            // thread (send_thread.rs); not with frame generation, Reflex marks, or a
            // frame read back at once (no slot).
            let behind = p.pace.is_none()
                && slot.is_some()
                && streamline_ready
                && presenting.is_none()
                && !crate::fg::wanted()
                && p.xess.is_none()
                && send_thread::present_behind()
                && send_thread::queue_present(p.swap_chain.clone(), frame);
            // The frame pacer presents from its own thread and queue, when the card has finished
            // the composite and at the frame's beat.
            if let (Some(pace), Some(index)) = (&p.pace, picture_of_pacer) {
                pace.hand(index, p.swap_chain.clone(), fenced, frame, crate::frame::present_deadline());
            }
            // An async Present has no result here; only a failed direct call
            // can make this frame's return value None.
            let (direct_present_ok, presented) = if !behind && p.pace.is_none() {
                xess_timing.mark(3);
                send_thread::wait_idle();
                xess_timing.mark(4);
                let called = crate::streamline::present_called(&presenting);
                let xess_submitted = xess_frame.is_some_and(|(id, _)| crate::frame::xess_submit_end(id));
                let (ok, presented) = {
                    crate::frame::hold_present(crate::frame::present_deadline(), None);
                    // Timed after the hold (ours, up to a tick on purpose): see the
                    // same order in `send_thread::queue_present`.
                    let _call = crate::freeze::call("Present", 0);
                    xess_timing.mark(5);
                    let ready = streamline_ready && if let (Some(session), Some((id, tagged))) = (p.xess.as_mut(), xess_frame) {
                        session.present_begins(id, tagged && xess_submitted && crate::frame::xess_adaptive_allow())
                            && (crate::frame::xess_present_start(id) || !tagged || !xess_submitted || session.disable_for_present(id))
                    } else { true };
                    xess_timing.mark(6);
                    if !ready {
                        // A failed SDK state/ID transition must not present
                        // using stale inputs on the proxy.
                        if let Some((id, _)) = xess_frame {
                            crate::frame::xess_present_abort(id);
                            crate::frame::xess_adaptive_reset();
                        }
                        (false, false)
                    } else {
                        let result = p.swap_chain.Present(present_interval(), DXGI_PRESENT(0));
                        xess_timing.mark(7);
                        if let Some((id, _)) = xess_frame {
                            let returned = std::time::Instant::now();
                            crate::frame::xess_present_end(id);
                            crate::frame::xess_adaptive_present(result.0 == 0, returned);
                        }
                        // A status such as DXGI_STATUS_OCCLUDED may not present a new frame.
                        (note_present_result(frame, "direct", result), result.0 == 0)
                    }
                };
                crate::streamline::present_returned(called);
                xess_timing.mark(8);
                (ok, presented)
            } else {
                (true, false)
            };
            crate::streamline::present_ends(presenting, presented);
            crate::fg::present_end(frame);
            if let (Some(session), Some((id, _))) = (p.xess.as_mut(), xess_frame) {
                session.present_ends(id, presented);
                xess_timing.mark(9);
                session.record_present_timing(xess_timing, frame);
            }
            if presented && (crate::streamline::shown_per_frame() > 1 || crate::fg::shown_rate().is_some() || crate::xess::shown_per_frame() > 1) {
                super::screen::fg_oversize(p.hwnd, [width, height], frame);
            }
            showing.next("the frame meter");
            p.panel.frame(p.meter.line_due());
            p.menu.frame();
            p.meter.frame(p.hwnd);
            showing.end();
            if p.xess.as_ref().is_some_and(|s| s.failed()) {
                // No work may reference the proxy or its buffers at destroy.
                // A fatal SDK error also disables future proxy creation for
                // this run, so the next frame uses a native swap chain.
                drop(back);
                settle_now(WHY_SYNC);
                send_thread::wait_presented();
                crate::frame::xess_adaptive_reset();
                *presenter = None;
            }
            #[cfg(feature = "diagnostics")]
            return direct_present_ok.then(|| probe.is_some_and(|b| crate::capture::black(&b)));
            #[cfg(not(feature = "diagnostics"))]
            direct_present_ok.then_some(false)
        }
    }

    /// Lets the swap chain and what presents with it go, once everything
    /// sent has run (`victory upscaler-check`: before Streamline is shut
    /// down; nothing presents afterwards).
    pub(crate) fn drop_presenter(&self) {
        settle_now(WHY_SYNC);
        send_thread::wait_presented();
        let mut presenter = self.presenter.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(session) = presenter.as_mut().and_then(|p| p.xess.as_mut()) {
            crate::frame::xess_adaptive_reset();
            let _ = session.resizing();
        }
        *presenter = None;
    }

    fn presenter(
        &self,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
    ) -> windows::core::Result<Presenter> {
        let hwnd = match title_window() {
            Some(hwnd) => hwnd,
            None => window(width, height)?,
        };
        self.log_video_memory("right before the swap chain is made");
        let copy = self.new_list()?;
        copy.close();
        // SAFETY: plain object creation for our window.
        unsafe {
            let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
            // With frame generation on, the factory is Streamline's proxy of it.
            let factory = if crate::xess::asked() { factory } else { crate::fg::factory(&self.device, factory) };
            // The frame pacer's swap chain is on a queue of its own (`pace_thread.rs`).
            let pace = pace_thread::eligible().then(|| pace_thread::Chain::new(self)).flatten();
            let queue = pace.as_ref().map_or(&self.queue, |p| p.queue());
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width,
                Height: height,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: BUFFERS,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                ..Default::default()
            };
            // With frame generation, through Streamline's factory proxy and
            // on its queue proxy: the swap chain is its proxy.
            let xess_proxy = crate::xess::asked().then(|| crate::xess::create_swapchain(&self.device, &self.queue, &factory, hwnd, &desc)).flatten();
            let (swap_chain, xess) = if let Some((proxy, session)) = xess_proxy {
                let _ = factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);
                (proxy, Some(session))
            } else if crate::xess::asked() {
                // SDK unavailable or unsupported adapter: a normal native
                // swap chain, with NGX SR still enabled.
                let chain = factory.CreateSwapChainForHwnd(&self.queue, hwnd, &desc, None, None)?.cast::<IDXGISwapChain3>()?;
                no_alt_enter(&chain, &factory, hwnd);
                (chain, None)
            } else {
            let proxied = crate::streamline::swap_chain_factory(&factory).map(|(proxy, queue)| {
                proxy
                    .CreateSwapChainForHwnd(&queue, hwnd, &desc, None, None)
                    .and_then(|s| s.cast::<IDXGISwapChain3>())
            });
            let swap_chain = match proxied {
                Some(Ok(swap_chain)) => {
                    crate::streamline::swap_chain_made(true, None);
                    // Frame generation must be off across a change between
                    // windowed and full screen (Streamline's guide, 12.0):
                    // the system's own Alt+Enter is not taken for this window.
                    if let Ok(parent) = swap_chain.GetParent::<IDXGIFactory1>() {
                        let _ = parent.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);
                    }
                    swap_chain
                }
                Some(Err(e)) => {
                    crate::streamline::swap_chain_made(false, Some(&e));
                    let chain = factory.CreateSwapChainForHwnd(&self.queue, hwnd, &desc, None, None)?.cast::<IDXGISwapChain3>()?;
                    no_alt_enter(&chain, &factory, hwnd);
                    chain
                }
                // (`VICTORY_STREAMLINE_PRESENT=1`, DLSS without frame
                // generation: Streamline's proxy of it, for its present hook.)
                None => {
                    let chain = factory.CreateSwapChainForHwnd(queue, hwnd, &desc, None, None)?.cast::<IDXGISwapChain3>()?;
                    no_alt_enter(&chain, &factory, hwnd);
                    crate::streamline::present_hooked(chain)
                }
            };
                (swap_chain, None)
            };
            // HDR10 output (`VICTORY_HDR`): colour space and metadata for the chain just made
            if crate::hdr::active() {
                crate::hdr::set_swap_chain(&swap_chain);
            }
            tracing::info!(width, height, format = format.0, "presenting to a window");
            self.log_video_memory("right after the swap chain is made");
            Ok(Presenter {
                pace,
                swap_chain,
                width,
                height,
                format,
                copy,
                ahead: Vec::new(),
                hwnd,
                meter: Meter::new(),
                composer: None,
                panel: panel::Panel::new(),
                menu: menu::Menu::new(),
                xess,
            })
        }
    }
}

#[cfg(test)]
mod present_result_tests {
    use super::*;

    #[test]
    fn present_errors_keep_distinct_device_loss_reasons() {
        use windows::core::HRESULT;
        assert_eq!(present_failure_code(HRESULT(0)), None);
        assert_eq!(present_failure_code(HRESULT(1)), None);
        assert_eq!(present_failure_code(HRESULT(0x887a0005u32 as i32)), Some(0x887a0005));
        assert_eq!(present_failure_code(HRESULT(0x887a0020u32 as i32)), Some(0x887a0020));
        assert_eq!(present_error_category(0x887a0005), "device_removed");
        assert_eq!(present_error_category(0x887a0006), "device_hung");
        assert_eq!(present_error_category(0x887a0007), "device_reset");
        assert_eq!(present_error_category(0x887a0020), "driver_internal_error");
        assert_eq!(present_error_category(0x887a0001), "other");
    }

    #[test]
    fn direct_present_hresult_gates_returned_frame() {
        use windows::core::HRESULT;
        // The direct production path uses this same result to gate Option
        // only after Streamline, FG and frame-meter cleanup has run.
        assert_eq!(note_present_result(1, "direct", HRESULT(0)).then_some(false), Some(false));
        assert_eq!(note_present_result(2, "direct", HRESULT(1)).then_some(false), Some(false));
        assert_eq!(note_present_result(3, "direct", HRESULT(0x887a0005u32 as i32)).then_some(false), None);
    }
}

#[cfg(test)]
mod resize_gate_tests {
    use super::resize_allowed;

    #[test]
    fn resize_requires_both_off_paths_to_succeed() {
        assert!(resize_allowed(true, true));
        assert!(!resize_allowed(false, true));
        assert!(!resize_allowed(true, false));
        assert!(!resize_allowed(false, false));
    }
}

/// Only a composed plane in the back buffer's colour space can be tagged.
fn streamline_overlay<T>(separate: bool, original: Option<T>, scaled: Option<T>) -> Option<T> {
    scaled.or(original).filter(|_| separate)
}

#[test]
fn streamline_present_uses_the_output_sized_interface() {
    let original = Some(([3840, 2160], D3D12_RESOURCE_STATE_COMMON.0));
    let scaled = Some(([2560, 1440], D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0));
    assert_eq!(streamline_overlay(true, original, scaled), scaled);
    assert_eq!(streamline_overlay(true, original, None), original);
    assert_eq!(streamline_overlay(false, original, scaled), None);
}
