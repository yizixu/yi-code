use super::WinRtApartment;
use anyhow::{Context as _, Result, bail, ensure};
use gpui::RenderImage;
use image::{Frame, RgbaImage};
use yi_session::{i18n::t, tf};
use std::{
    path::Path,
    ptr,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use windows::{
    Foundation::{TimeSpan, TypedEventHandler},
    Graphics::DirectX::Direct3D11::IDirect3DSurface,
    Media::{
        Core::MediaSource,
        Playback::{
            IMediaPlaybackSource, MediaPlaybackSession, MediaPlaybackState, MediaPlayer,
            MediaPlayerFailedEventArgs,
        },
    },
    Storage::StorageFile,
    Win32::{
        Graphics::{
            Direct3D::{
                D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_10_0,
                D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
            },
            Direct3D11::{
                D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
                D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
                D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
                ID3D11Texture2D,
            },
            Dxgi::{
                Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC},
                IDXGISurface,
            },
        },
        System::WinRT::Direct3D11::CreateDirect3D11SurfaceFromDXGISurface,
    },
    core::{HSTRING, Interface},
};

const MAX_VIDEO_EDGE: u32 = 1280;
const OPEN_TIMEOUT: Duration = Duration::from_secs(6);
const FIRST_FRAME_TIMEOUT: Duration = Duration::from_millis(1800);
const TICKS_PER_SECOND: f64 = 10_000_000.0;
const PLAYBACK_RATES: [f64; 5] = [1.0, 1.25, 1.5, 2.0, 0.5];

#[cfg(test)]
use super::is_video_extension;

#[derive(Clone, Debug)]
pub struct VideoSnapshot {
    pub width: u32,
    pub height: u32,
    pub duration: Duration,
    pub position: Duration,
    pub playing: bool,
    pub ended: bool,
    pub muted: bool,
    pub looping: bool,
    pub rate: f64,
    pub error: Option<String>,
}

#[derive(Clone)]
pub struct VideoPreview {
    inner: Arc<VideoInner>,
    wake_rx: async_channel::Receiver<()>,
}

struct VideoInner {
    player: MediaPlayer,
    session: MediaPlaybackSession,
    shared: Arc<VideoShared>,
    tokens: EventTokens,
}

struct EventTokens {
    opened: i64,
    frame: i64,
    ended: i64,
    failed: i64,
    state: i64,
}

struct VideoShared {
    closed: AtomicBool,
    wake_tx: async_channel::Sender<()>,
    state: Mutex<VideoState>,
    ready: Condvar,
    surface: Mutex<VideoSurface>,
}

#[derive(Default)]
struct VideoState {
    opened: bool,
    has_frame: bool,
    width: u32,
    height: u32,
    duration: Duration,
    playing: bool,
    ended: bool,
    muted: bool,
    looping: bool,
    rate: f64,
    error: Option<String>,
    latest_frame: Option<Arc<RenderImage>>,
}

struct VideoSurface {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    width: u32,
    height: u32,
    render_tex: Option<ID3D11Texture2D>,
    staging_tex: Option<ID3D11Texture2D>,
    winrt_surface: Option<IDirect3DSurface>,
}

// D3D11 device is created with ID3D11Multithread::SetMultithreadProtected(true)
// and all surface access is serialized behind `VideoShared::surface`.
unsafe impl Send for VideoSurface {}

impl Drop for VideoInner {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::SeqCst);
        let _ = self.player.RemoveMediaOpened(self.tokens.opened);
        let _ = self.player.RemoveVideoFrameAvailable(self.tokens.frame);
        let _ = self.player.RemoveMediaEnded(self.tokens.ended);
        let _ = self.player.RemoveMediaFailed(self.tokens.failed);
        let _ = self.session.RemovePlaybackStateChanged(self.tokens.state);
        let _ = self.player.Pause();
        let _ = self.player.SetSource(None::<&IMediaPlaybackSource>);
        let _ = self.player.Close();
    }
}

pub(super) fn open(path: &Path) -> Result<VideoPreview> {
    let _apartment = WinRtApartment::new()?;
    let (device, context) = create_d3d11_device().context(t(
        "Unable to initialize video hardware renderer",
        "无法初始化视频硬件渲染设备",
    ))?;
    let player = MediaPlayer::new().context(t(
        "Unable to create system media player",
        "无法创建系统媒体播放器",
    ))?;
    player.SetIsVideoFrameServerEnabled(true).context(t(
        "Unable to enable video frame output",
        "无法启用视频帧输出",
    ))?;
    player.SetAutoPlay(false)?;
    let session = player.PlaybackSession().context(t(
        "Unable to acquire media playback session",
        "无法获取媒体播放会话",
    ))?;

    let (wake_tx, wake_rx) = async_channel::bounded(1);
    let shared = Arc::new(VideoShared {
        closed: AtomicBool::new(false),
        wake_tx,
        state: Mutex::new(VideoState {
            rate: 1.0,
            ..Default::default()
        }),
        ready: Condvar::new(),
        surface: Mutex::new(VideoSurface {
            device,
            context,
            width: 0,
            height: 0,
            render_tex: None,
            staging_tex: None,
            winrt_surface: None,
        }),
    });

    let opened_token = {
        let shared = shared.clone();
        player.MediaOpened(&TypedEventHandler::new(
            move |sender: windows::core::Ref<MediaPlayer>, _| {
                if shared.closed.load(Ordering::Acquire) {
                    return Ok(());
                }
                if let Some(player) = sender.as_ref()
                    && let Ok(session) = player.PlaybackSession()
                {
                    let width = session.NaturalVideoWidth().unwrap_or(0);
                    let height = session.NaturalVideoHeight().unwrap_or(0);
                    let duration = session
                        .NaturalDuration()
                        .ok()
                        .map(timespan_to_duration)
                        .unwrap_or_default();
                    if width > 0 && height > 0 {
                        let (rw, rh) = fit_video_size(width, height, MAX_VIDEO_EDGE);
                        if let Ok(mut surface) = shared.surface.lock() {
                            let _ = surface.ensure_size(rw, rh);
                        }
                    }
                    if let Ok(mut state) = shared.state.lock() {
                        state.opened = true;
                        state.width = width;
                        state.height = height;
                        state.duration = duration;
                        if width == 0 || height == 0 {
                            state.error = Some(
                                t(
                                    "This video has no displayable video track. Please open it with the default app.",
                                    "此视频不包含可显示的画面轨道，请使用系统默认应用打开。",
                                )
                                .into(),
                            );
                        }
                    }
                    // Nudge the frame server to emit frame 0 while paused.
                    let _ = session.SetPosition(TimeSpan { Duration: 0 });
                    shared.ready.notify_all();
                    let _ = shared.wake_tx.try_send(());
                }
                Ok(())
            },
        ))?
    };

    let frame_token = {
        let shared = shared.clone();
        player.VideoFrameAvailable(&TypedEventHandler::new(
            move |sender: windows::core::Ref<MediaPlayer>, _| {
                if shared.closed.load(Ordering::Acquire) {
                    return Ok(());
                }
                let Some(player) = sender.as_ref() else {
                    return Ok(());
                };
                let frame = {
                    let Ok(mut surface) = shared.surface.lock() else {
                        return Ok(());
                    };
                    if surface.winrt_surface.is_none()
                        && let Ok(session) = player.PlaybackSession()
                    {
                        let w = session.NaturalVideoWidth().unwrap_or(0);
                        let h = session.NaturalVideoHeight().unwrap_or(0);
                        if w > 0 && h > 0 {
                            let (rw, rh) = fit_video_size(w, h, MAX_VIDEO_EDGE);
                            let _ = surface.ensure_size(rw, rh);
                        }
                    }
                    surface.capture_frame(player).ok()
                };
                if let Some(frame) = frame {
                    if let Ok(mut state) = shared.state.lock() {
                        state.latest_frame = Some(frame);
                        state.has_frame = true;
                    }
                    shared.ready.notify_all();
                    let _ = shared.wake_tx.try_send(());
                }
                Ok(())
            },
        ))?
    };

    let ended_token = {
        let shared = shared.clone();
        player.MediaEnded(&TypedEventHandler::new(move |_, _| {
            if shared.closed.load(Ordering::Acquire) {
                return Ok(());
            }
            if let Ok(mut state) = shared.state.lock() {
                state.playing = false;
                state.ended = true;
            }
            let _ = shared.wake_tx.try_send(());
            Ok(())
        }))?
    };

    let failed_token = {
        let shared = shared.clone();
        player.MediaFailed(&TypedEventHandler::new(
            move |_, args: windows::core::Ref<MediaPlayerFailedEventArgs>| {
                if shared.closed.load(Ordering::Acquire) {
                    return Ok(());
                }
                let detail = args
                    .as_ref()
                    .and_then(|a| a.ErrorMessage().ok())
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                let message = if detail.trim().is_empty() {
                    t(
                        "Unable to decode this video format or codec. Please open it with the default app.",
                        "无法解码此视频格式或编码，请使用系统默认应用打开。",
                    )
                    .to_owned()
                } else {
                    tf!(
                        "Unable to decode this video ({}). Please open it with the default app.",
                        "无法解码此视频（{}），请使用系统默认应用打开。",
                        detail.trim()
                    )
                };
                if let Ok(mut state) = shared.state.lock() {
                    state.playing = false;
                    state.error = Some(message);
                }
                shared.ready.notify_all();
                let _ = shared.wake_tx.try_send(());
                Ok(())
            },
        ))?
    };

    let state_token = {
        let shared = shared.clone();
        session.PlaybackStateChanged(&TypedEventHandler::new(
            move |sender: windows::core::Ref<MediaPlaybackSession>, _| {
                if shared.closed.load(Ordering::Acquire) {
                    return Ok(());
                }
                if let Some(session) = sender.as_ref()
                    && let Ok(playback_state) = session.PlaybackState()
                {
                    let playing = playback_state == MediaPlaybackState::Playing;
                    if let Ok(mut state) = shared.state.lock() {
                        state.playing = playing;
                        if playing {
                            state.ended = false;
                        }
                    }
                    let _ = shared.wake_tx.try_send(());
                }
                Ok(())
            },
        ))?
    };

    let inner = Arc::new(VideoInner {
        player,
        session,
        shared: shared.clone(),
        tokens: EventTokens {
            opened: opened_token,
            frame: frame_token,
            ended: ended_token,
            failed: failed_token,
            state: state_token,
        },
    });

    let win_path = HSTRING::from(dunce::simplified(path).as_os_str());
    let file = StorageFile::GetFileFromPathAsync(&win_path)
        .context(t("Unable to open video file", "无法打开视频文件"))?
        .join()
        .context(t("Unable to open video file", "无法打开视频文件"))?;
    let source = MediaSource::CreateFromStorageFile(&file)
        .context(t("Unable to load video media source", "无法加载视频媒体源"))?;
    let playback_source: IMediaPlaybackSource = source.cast()?;
    inner.player.SetSource(&playback_source)?;
    let _ = inner.player.Pause();

    // Wait for MediaOpened or MediaFailed.
    let deadline = Instant::now() + OPEN_TIMEOUT;
    let mut guard = shared.state.lock().unwrap_or_else(|e| e.into_inner());
    while !guard.opened && guard.error.is_none() {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        let (next, result) = shared
            .ready
            .wait_timeout(guard, remaining)
            .unwrap_or_else(|e| e.into_inner());
        guard = next;
        if result.timed_out() {
            break;
        }
    }
    if let Some(error) = guard.error.clone() {
        bail!("{error}");
    }
    ensure!(
        guard.opened,
        "{}",
        t(
            "Timed out loading video. Please open it with the default app.",
            "加载视频超时，请使用系统默认应用打开。",
        )
    );

    // Briefly wait for the initial poster frame so the user doesn't see a blank box.
    let frame_deadline = Instant::now() + FIRST_FRAME_TIMEOUT;
    let mut nudged = false;
    while !guard.has_frame && guard.error.is_none() {
        let Some(remaining) = frame_deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        let wait = if !nudged {
            remaining.min(Duration::from_millis(250))
        } else {
            remaining
        };
        let (next, result) = shared
            .ready
            .wait_timeout(guard, wait)
            .unwrap_or_else(|e| e.into_inner());
        guard = next;
        if !guard.has_frame && !nudged && result.timed_out() {
            nudged = true;
            drop(guard);
            let _ = inner.player.StepForwardOneFrame();
            guard = shared.state.lock().unwrap_or_else(|e| e.into_inner());
        } else if result.timed_out() {
            break;
        }
    }
    if let Some(error) = guard.error.clone() {
        bail!("{error}");
    }
    drop(guard);

    Ok(VideoPreview { inner, wake_rx })
}

impl VideoPreview {
    pub fn wake_rx(&self) -> async_channel::Receiver<()> {
        self.wake_rx.clone()
    }

    pub fn take_frame(&self) -> Option<Arc<RenderImage>> {
        let mut guard = self
            .inner
            .shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.latest_frame.take()
    }

    pub fn snapshot(&self) -> VideoSnapshot {
        let position = self
            .inner
            .session
            .Position()
            .ok()
            .map(timespan_to_duration)
            .unwrap_or_default();
        let guard = self
            .inner
            .shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let duration = guard.duration;
        let position = if guard.ended && !duration.is_zero() {
            duration
        } else if !duration.is_zero() {
            position.min(duration)
        } else {
            position
        };
        VideoSnapshot {
            width: guard.width,
            height: guard.height,
            duration,
            position,
            playing: guard.playing,
            ended: guard.ended,
            muted: guard.muted,
            looping: guard.looping,
            rate: guard.rate,
            error: guard.error.clone(),
        }
    }

    pub fn toggle_play(&self) {
        let (playing, ended) = {
            let guard = self
                .inner
                .shared
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            (guard.playing, guard.ended)
        };
        if playing {
            self.pause();
        } else {
            if ended {
                let _ = self.inner.session.SetPosition(TimeSpan { Duration: 0 });
            }
            if self.inner.player.Play().is_ok()
                && let Ok(mut guard) = self.inner.shared.state.lock()
            {
                guard.playing = true;
                guard.ended = false;
            }
            let _ = self.inner.shared.wake_tx.try_send(());
        }
    }

    pub fn pause(&self) {
        let _ = self.inner.player.Pause();
        if let Ok(mut guard) = self.inner.shared.state.lock() {
            guard.playing = false;
        }
        let _ = self.inner.shared.wake_tx.try_send(());
    }

    pub fn seek_fraction(&self, fraction: f64) {
        let fraction = fraction.clamp(0.0, 1.0);
        let duration = {
            let guard = self
                .inner
                .shared
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.duration
        };
        if duration.is_zero() {
            return;
        }
        let target_secs = duration.as_secs_f64() * fraction;
        let ticks = (target_secs * TICKS_PER_SECOND).round().max(0.0) as i64;
        let _ = self.inner.session.SetPosition(TimeSpan { Duration: ticks });
        if let Ok(mut guard) = self.inner.shared.state.lock() {
            guard.ended = false;
        }
        let _ = self.inner.shared.wake_tx.try_send(());
    }

    pub fn toggle_mute(&self) {
        let next = {
            let mut guard = self
                .inner
                .shared
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.muted = !guard.muted;
            guard.muted
        };
        let _ = self.inner.player.SetIsMuted(next);
        let _ = self.inner.shared.wake_tx.try_send(());
    }

    pub fn toggle_loop(&self) {
        let next = {
            let mut guard = self
                .inner
                .shared
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.looping = !guard.looping;
            guard.looping
        };
        let _ = self.inner.player.SetIsLoopingEnabled(next);
        let _ = self.inner.shared.wake_tx.try_send(());
    }

    pub fn cycle_rate(&self) {
        let next = {
            let mut guard = self
                .inner
                .shared
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let idx = PLAYBACK_RATES
                .iter()
                .position(|&r| (r - guard.rate).abs() < 0.01)
                .map_or(0, |i| (i + 1) % PLAYBACK_RATES.len());
            guard.rate = PLAYBACK_RATES[idx];
            guard.rate
        };
        let _ = self.inner.session.SetPlaybackRate(next);
        let _ = self.inner.shared.wake_tx.try_send(());
    }
}

impl VideoSurface {
    fn ensure_size(&mut self, width: u32, height: u32) -> Result<()> {
        if self.width == width && self.height == height && self.winrt_surface.is_some() {
            return Ok(());
        }
        let render_desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let staging_desc = D3D11_TEXTURE2D_DESC {
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..render_desc
        };
        let mut render_tex = None;
        let mut staging_tex = None;
        unsafe {
            self.device
                .CreateTexture2D(&render_desc, None, Some(&mut render_tex))?;
            self.device
                .CreateTexture2D(&staging_desc, None, Some(&mut staging_tex))?;
        }
        let render_tex = render_tex.context(t(
            "Failed to create video render texture",
            "创建视频渲染纹理失败",
        ))?;
        let staging_tex = staging_tex.context(t(
            "Failed to create video staging texture",
            "创建视频读取纹理失败",
        ))?;
        let dxgi_surface: IDXGISurface = render_tex.cast()?;
        let inspectable = unsafe { CreateDirect3D11SurfaceFromDXGISurface(&dxgi_surface)? };
        let winrt_surface: IDirect3DSurface = inspectable.cast()?;

        self.width = width;
        self.height = height;
        self.render_tex = Some(render_tex);
        self.staging_tex = Some(staging_tex);
        self.winrt_surface = Some(winrt_surface);
        Ok(())
    }

    fn capture_frame(&self, player: &MediaPlayer) -> Result<Arc<RenderImage>> {
        let surface = self
            .winrt_surface
            .as_ref()
            .context(t("Video texture is not ready", "视频纹理尚未就绪"))?;
        let render_tex = self
            .render_tex
            .as_ref()
            .context(t("Video texture is not ready", "视频纹理尚未就绪"))?;
        let staging_tex = self.staging_tex.as_ref().context(t(
            "Video staging texture is not ready",
            "视频读取纹理尚未就绪",
        ))?;
        let width = self.width;
        let height = self.height;
        ensure!(
            width > 0 && height > 0,
            "{}",
            t("Invalid video dimensions", "视频尺寸无效")
        );

        player.CopyFrameToVideoSurface(surface)?;
        unsafe {
            self.context.CopyResource(staging_tex, render_tex);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(staging_tex, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let row_bytes = (width as usize) * 4;
            let pitch = mapped.RowPitch as usize;
            let mut bgra = vec![0u8; row_bytes * (height as usize)];
            let src = mapped.pData.cast::<u8>();
            for y in 0..(height as usize) {
                ptr::copy_nonoverlapping(
                    src.add(y * pitch),
                    bgra.as_mut_ptr().add(y * row_bytes),
                    row_bytes,
                );
            }
            self.context.Unmap(staging_tex, 0);
            // Ensure opaque alpha so transparent surface defaults never fade out video frames.
            for pixel in bgra.as_chunks_mut::<4>().0 {
                pixel[3] = 255;
            }
            let buffer = RgbaImage::from_raw(width, height, bgra)
                .context(t("Invalid video frame image", "视频帧图像无效"))?;
            Ok(Arc::new(RenderImage::new([Frame::new(buffer)])))
        }
    }
}

fn create_d3d11_device() -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let feature_levels = [
        D3D_FEATURE_LEVEL_11_1,
        D3D_FEATURE_LEVEL_11_0,
        D3D_FEATURE_LEVEL_10_1,
        D3D_FEATURE_LEVEL_10_0,
    ];
    let mut last_error = None;
    for driver in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
        let mut device = None;
        let mut context = None;
        let res = unsafe {
            D3D11CreateDevice(
                None,
                driver,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        };
        match res {
            Ok(()) => {
                if let (Some(device), Some(context)) = (device, context) {
                    if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                        unsafe {
                            let _ = mt.SetMultithreadProtected(true);
                        }
                    }
                    return Ok((device, context));
                }
            }
            Err(err) => last_error = Some(err),
        }
    }
    Err(last_error.map_or_else(
        || {
            anyhow::anyhow!(
                "{}",
                t(
                    "Failed to create Direct3D11 device",
                    "创建 Direct3D11 设备失败"
                )
            )
        },
        anyhow::Error::from,
    ))
}

pub(crate) fn fit_video_size(width: u32, height: u32, max_edge: u32) -> (u32, u32) {
    let longest = width.max(height);
    if longest <= max_edge || longest == 0 {
        return (width.max(1), height.max(1));
    }
    let scale = max_edge as f64 / longest as f64;
    let w = ((width as f64 * scale).round() as u32).max(1);
    let h = ((height as f64 * scale).round() as u32).max(1);
    (w, h)
}

fn timespan_to_duration(span: TimeSpan) -> Duration {
    if span.Duration <= 0 {
        return Duration::ZERO;
    }
    Duration::from_nanos((span.Duration as u64).saturating_mul(100))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_extensions_and_size_scaling() {
        assert!(is_video_extension("mp4"));
        assert!(is_video_extension("mov"));
        assert!(is_video_extension("webm"));
        assert!(is_video_extension("mkv"));
        assert!(is_video_extension("avi"));
        assert!(is_video_extension("wmv"));
        assert!(!is_video_extension("png"));
        assert!(!is_video_extension("pdf"));

        assert_eq!(fit_video_size(640, 360, 1280), (640, 360));
        assert_eq!(fit_video_size(3840, 2160, 1280), (1280, 720));
        assert_eq!(fit_video_size(1080, 1920, 1280), (720, 1280));
        assert_eq!(
            timespan_to_duration(TimeSpan {
                Duration: 15_500_000
            }),
            Duration::from_millis(1550)
        );
    }

    #[test]
    fn rejects_invalid_video_file_gracefully() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let bad = dir.path().join("broken.mp4");
        std::fs::write(&bad, b"not a real mp4 file")?;
        let err = open(&bad).err().expect("corrupt mp4 should fail");
        assert!(err.to_string().contains("Unable to decode"), "{err:#}");
        Ok(())
    }

    #[test]
    fn opens_decodes_seeks_and_releases_real_mp4_file() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mp4 = dir.path().join("clip.mp4");
        let generated = std::process::Command::new("ffmpeg")
            .args([
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x180:rate=24:duration=1.5",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-movflags",
                "+faststart",
            ])
            .arg(&mp4)
            .output();
        let Ok(out) = generated else {
            // Skip gracefully on environments without ffmpeg installed.
            return Ok(());
        };
        if !out.status.success() {
            return Ok(());
        }

        let preview = open(&mp4)?;
        let snap = preview.snapshot();
        assert_eq!((snap.width, snap.height), (320, 180));
        assert!(snap.duration >= Duration::from_secs(1));
        assert!(!snap.playing);
        assert!(snap.error.is_none());

        let frame = preview
            .take_frame()
            .expect("initial poster frame should be decoded");
        assert_eq!(
            frame.size(0),
            gpui::size(gpui::DevicePixels(320), gpui::DevicePixels(180))
        );

        preview.toggle_mute();
        assert!(preview.snapshot().muted);
        preview.toggle_loop();
        assert!(preview.snapshot().looping);
        preview.cycle_rate();
        assert!((preview.snapshot().rate - 1.25).abs() < 0.01);
        preview.seek_fraction(0.5);

        preview.toggle_play();
        std::thread::sleep(Duration::from_millis(120));
        preview.pause();
        assert!(!preview.snapshot().playing);

        // Dropping the preview must immediately release the OS file handle on Windows.
        drop(preview);
        std::fs::remove_file(&mp4).context("video file handle was not released on drop")?;
        Ok(())
    }
}
