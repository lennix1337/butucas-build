//! The picture's way out: the title's planes composed or copied into the swap chain's buffer and
//! presented (`Host::present_planes_with`), and the swap chain made for it.

use super::*;

/// Both Streamline callers must accept OFF before old swap-chain buffers go.
fn resize_allowed(fg_off: bool, streamline_off: bool) -> bool {
    fg_off && streamline_off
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
        if let Some(p) = presenter.as_ref()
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
            let streamline_off = crate::streamline::resizing();
            if !resize_allowed(fg_off, streamline_off) {
                return None;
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
        // SAFETY: our swap chain, list and live source texture(s).
        unsafe {
            // VICTORY_PRESENT_BEHIND: the index is the one after the last Present.
            send_thread::wait_presented();
            let index = p.swap_chain.GetCurrentBackBufferIndex();
            let Ok(back) = p.swap_chain.GetBuffer::<ID3D12Resource>(index) else {
                return None;
            };
            // Sent ahead ([`late_free_present`]) unless the frame is to be
            // read back at once (a saved or listed frame): then a list of
            // its own, one whose last flight has finished or a new one.
            #[cfg(feature = "diagnostics")]
            let read_now = crate::capture::wanted(frame) || crate::capture::listed(frame);
            #[cfg(not(feature = "diagnostics"))]
            let read_now = false;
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
                        let scaled = (!hdr && crate::fg::wants_ui_copy(frame, [width, height], over))
                            .then(|| composer.record_ui(self, compose_slot, list, (over, over_fmt), (width, height)))
                            .flatten();
                        crate::fg::tag_planes(frame, list, [width, height], texture, scaled.as_ref().unwrap_or(over));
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
            stamps::finish(marks, list);
            copy.close();
            let flown = match slot {
                Some(i) => {
                    let flown = self.execute_own(copy);
                    p.ahead[i].1 = flown;
                    flown
                }
                None => {
                    self.execute(&[copy]);
                    0
                }
            };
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
            let presenting = crate::streamline::present_begins(
                frame,
                crate::streamline::Planes {
                    base: (texture, state_u32),
                    overlay: overlay.filter(|_| composed && !hdr_blend),
                    size: [width, height],
                    hdr_blend,
                },
            );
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
            let behind = slot.is_some()
                && presenting.is_none()
                && !crate::fg::wanted()
                && send_thread::present_behind()
                && send_thread::queue_present(p.swap_chain.clone(), frame);
            // An async Present has no result here; only a failed direct call
            // can make this frame's return value None.
            let (direct_present_ok, presented) = if !behind {
                send_thread::wait_idle();
                let called = crate::streamline::present_called(&presenting);
                let (ok, presented) = {
                    let _call = crate::freeze::call("Present", 0);
                    crate::frame::hold_present(crate::frame::present_deadline(), None);
                    let result = p.swap_chain.Present(0, DXGI_PRESENT(0));
                    // A status such as DXGI_STATUS_OCCLUDED may not present a new frame.
                    (note_present_result(frame, "direct", result), result.0 == 0)
                };
                crate::streamline::present_returned(called);
                (ok, presented)
            } else {
                (true, false)
            };
            crate::streamline::present_ends(presenting, presented);
            crate::fg::present_end(frame);
            showing.next("the frame meter");
            p.panel.frame(p.meter.line_due());
            p.menu.frame();
            p.meter.frame(p.hwnd);
            showing.end();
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
        *self.presenter.lock().unwrap_or_else(|e| e.into_inner()) = None;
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
        // SAFETY: plain object creation for our window.
        unsafe {
            let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
            // With frame generation on, the factory is Streamline's proxy of it.
            let factory = crate::fg::factory(&self.device, factory);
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
                    factory.CreateSwapChainForHwnd(&self.queue, hwnd, &desc, None, None)?.cast::<IDXGISwapChain3>()?
                }
                // (`VICTORY_STREAMLINE_PRESENT=1`, DLSS without frame
                // generation: Streamline's proxy of it, for its present hook.)
                None => crate::streamline::present_hooked(
                    factory.CreateSwapChainForHwnd(&self.queue, hwnd, &desc, None, None)?.cast::<IDXGISwapChain3>()?,
                ),
            };
            // HDR10 output (`VICTORY_HDR`): colour space and metadata for the chain just made
            if crate::hdr::active() {
                crate::hdr::set_swap_chain(&swap_chain);
            }
            let copy = self.new_list()?;
            copy.close();
            tracing::info!(width, height, format = format.0, "presenting to a window");
            self.log_video_memory("right after the swap chain is made");
            Ok(Presenter {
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
