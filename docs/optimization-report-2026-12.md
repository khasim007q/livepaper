# Livepaper optimization report — December 2026

Machine and method as in `verification-2026-12.md`: Windows 11 Pro, RTX 5060, 20 CPU threads,
main monitor 2560×1440 @ 200 Hz. Each number comes from a probe that runs the real playback
thread on the primary monitor. Like the app, it trims the working set 5 s after starting, and
it samples itself every 2 s. Averages are from 10 s onwards. "Working set" is total working
set; "private" is committed private memory. Clips:

- **1080p30:** the 10 s detailed test clip (`record_sample make-clip`, 8 Mbps).
- **4K worst case:** 3840×2160 with 60 fps timestamps at 40 Mbps. The file declares 30 fps,
  so Livepaper gives it half the decoder threads a real 4K60 file gets.

## 1. What was fixed: CPU decode memory

Before and after were measured in the same session with the same probe, 40 s runs, at least
two runs each. CPU varies with background load, so it is given as a range.

| 1080p30 clip | Working set | Private | CPU (machine) | Dropped per 40 s | Threads |
|---|---|---|---|---|---|
| CPU decode, before | 237 MB | 372 MB | 2.9–3.2 % | 1 | 49–52 |
| **CPU decode, after** | **55–61 MB** | **112–117 MB** | **0.9–2.0 %** | 0–2 | 51–53 (most idle) |
| WARP (no usable GPU), before | 263–265 MB | 292–294 MB | 7.3 % | 1–2 | 49–57 |
| **WARP, after** | **79–80 MB** | **53–54 MB** | 7.2–10.4 %, usually 9–10 % | 0–1 | 32–33 |
| Hardware decode (unchanged) | 14–15 MB | 110 MB | 0.1–0.2 % | 0 | 32 |

All rows play at 30 frames/s. The hardware path's private number is mostly the graphics
driver's reserved memory. It is never touched, so it isn't in the working set or in Task
Manager's Memory column.

**4K worst case, after:** 307–312 MB working set, 166 % of a core, and about one dropped
frame per 5 s loop, on 2 decoder threads. Hardware decode plays the same clip in 16 MB with
none dropped. The CPU path wasn't measured at 4K before the fix.

**The trade on WARP:** memory falls by 185 MB, but CPU rises by about 2–3 points. WARP's
video processor (and its shader fallback, measured at the same 9–10 %) now does the NV12 →
RGB conversion that Media Foundation's faster converter used to do. WARP only runs when
there is no usable GPU (virtual machines, the basic display driver). Option 8 below reverses
the trade if CPU matters more there.

### Where the 236 MB went

Measured by switching one stage off at a time (1080p, working set):

| Stage | Working set |
|---|---|
| The decoder's extra worker threads. Windows' default is one per CPU thread (20 here), each with its own frame buffers. | about 115 MB |
| Media Foundation's RGB32 converter (NV12 → RGB32) | about 45 MB |
| Our upload: an 8 MB scratch copy, plus the driver's copies for the RGB32 textures | about 32 MB |
| Decoder with one thread, GPU device, the rest | about 44 MB |

### What changed

1. **Decoder worker threads are capped.** The rule is one thread per 1080p60 of pixels per
   second, from 1 to 4, worked out from the video's native size and frame rate, not the
   scaled output. 1080p30 or 1080p60 gets 1 thread, 1440p60 and 4K30 get 2, and 4K60 gets 4.
   One thread decodes 1080p30 in about a sixth of a core here. Fewer threads also *lowered*
   CPU use, because there is less coordination between them. With the RGB32 output still in
   place, going from 20 threads to 1 took CPU from 48 % to 30 % of a core.
   - Gotcha: the documentation says the setting takes `VT_UI4`, but Windows' H.264 decoder
     only accepts `VT_I4`. It must also be set after the output type is set, because the
     source reader builds the decoder then.
2. **The CPU decoder outputs NV12 instead of RGB32.** This removes Media Foundation's
   converter stage. The presenter already draws NV12 from the hardware path through the
   GPU's video processor, or the shader fallback.
3. **The frame goes straight from the decoder's buffer into an NV12 texture.** The 8 MB
   scratch copy is gone, and each upload is 3 MB instead of 8 MB at 1080p. The texture keeps
   the decoder's padded size (e.g. 320×192 for 320×180); the visible size crops it, as on
   the hardware path. The scaler is still added, but only when the video is larger than the
   monitor.

Tests:
- `cpu_decoder_threads_scale_with_pixels_per_second`
- `software_decoder_runs_few_worker_threads`
- `worker_threads_follow_the_video_not_the_scaled_output`
- `software_frames_arrive_as_nv12`
- `software_frame_draws_with_shader`
- `software_decoder_adds_a_scaler_only_for_oversized_video` (a guard: it already passed)

The others each failed before their change. The existing software, WARP and colour tests still
pass; they check red frames and black bars, which would fail if the chroma plane were
misplaced.

### Tried and ruled out

- **Low-latency mode on the CPU decoder** (`CODECAPI_AVLowLatencyMode`): it drops frames (6
  per 10 s loop at 1080p, 120 per 5 s loop at 4K) and saves nothing. This is the same
  behaviour that kept `MF_LOW_LATENCY` off this path before.
- **Setting the thread cap before the output type:** the decoder doesn't exist yet at that
  point. As a result the thread pool is already created when the cap lands. The extra
  threads stay idle and cost only their stacks, which is why the thread count stays at 52.

## 2. What is left, ranked

Gains marked *measured* were measured on this machine with throwaway changes; the others
are estimates.

| # | Optimization | Gain | Effort | Risk |
|---|---|---|---|---|
| 1 | **Let the GPU scale oversized videos on the CPU path.** Today a video larger than the monitor is scaled on the CPU by Media Foundation before upload. Keep that only on WARP, where the GPU is the CPU anyway. | *Measured*, 4K on a 1440p monitor: CPU 166 % → 78 % of a core, working set 312 → 275 MB | Small: drop the cap when the GPU is real; `software_path_caps_output_size` moves to WARP | Each upload is 12 MB instead of 5.5 MB at 4K (fine over PCIe; heavier on old integrated GPUs) |
| 2 | **4K CPU decode still holds about 275–310 MB.** That is the decoder's own reference frames and output queue (about 12 MB per 4K frame). The only lever is to drive the decoder ourselves (create it, feed it, and size its output pool) instead of through the source reader. | Estimated 100 MB or more at 4K; about 10 MB at 1080p | Large: drain, flush on seek, and format-change handling move into our code | Medium: this is the code that keeps loops seamless |
| 3 | **Upload through a write-only (dynamic) texture** instead of UpdateSubresource. That skips the driver's staging copy. | Estimated 5–10 MB at 1080p | Small | Some drivers refuse video-processor input views on dynamic textures, so it needs a fallback |
| 4 | **Create the decoder ourselves so the thread cap lands before its pool starts** (part of 2, or on its own). | About 20 idle threads gone; memory gain small (stacks) | Medium | Low |
| 5 | **Read the video's colour matrix** (`MF_MT_YUV_MATRIX`) instead of assuming BT.709. The CPU path now shares the hardware path's assumption; before, Media Foundation's converter read the file. | Correct colours for SD (BT.601) videos; no speed change | Small | Low |
| 6 | **Cache render-target and video-processor views** instead of re-creating them every frame (deferred minor from the final review). | A little CPU per frame on every path | Small | Low |
| 7 | **Hardware path:** already at 14–17 MB playing, 1 MB paused after the trim, 0.1–0.2 % CPU. Nothing worth doing; the 110 MB private is driver reservation that is never touched. | — | — | — |
| 8 | **WARP only: go back to RGB32 output** (Media Foundation's converter) and a BGRA upload, keeping the thread cap. | Estimated: CPU back to about 7.3 %; working set about 80 → 150 MB | Medium: brings back a second upload format and its shader | Low |

My recommendation: do 1 next (small, measured, halves CPU for 4K on CPU decode) and 5 with
it. 2 is only worth it if CPU decoding of 4K files turns out to matter in practice. That
happens only on machines without a hardware H.264 decoder, which is rare on Windows 11
hardware.
