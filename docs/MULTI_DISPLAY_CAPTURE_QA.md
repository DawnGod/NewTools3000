# Multi-display selection capture QA

This checklist is the acceptance gate for the GPUI multi-window selection overlay. The coordinate/session unit tests do not replace interactive testing on real desktop sessions.

## Before testing

- Use at least two physical or virtual displays.
- Record OS version, desktop session (for Linux: X11 or Wayland), GPU/driver, display arrangement, resolution, and scaling percentage for every display.
- Enable diagnostic logging with `RUST_LOG=debug` when launching the app.
- Refresh the capturable-display list before starting a selection.
- Confirm that the GPUI display snapshot and XCap monitor list can be matched without ambiguity. If matching fails, the app must refuse to start rather than guess.

## Interactive test matrix

| Scenario | Action | Expected result |
|---|---|---|
| Same-display selection | Drag and release on one display | One correctly sized image is saved. |
| Start on secondary | Start and finish on a non-primary display | The selection is mapped to the correct desktop coordinates. |
| Cross-display drag | Start on one display and release on another | All intersecting display portions are included in one output image. |
| Reverse direction | Drag from bottom-right toward top-left | The output rectangle is normalized and complete. |
| Negative desktop origin | Start on a display positioned left of or above the primary display | Negative desktop coordinates map to the correct output pixels. |
| Mixed DPI | Cross between displays with different scaling factors | Each display's segment is clipped and scaled correctly, without seams or duplicated pixels. |
| Pointer capture | Keep dragging after the pointer leaves the originating overlay | If the platform keeps delivering events to the source window, source-window coordinates remain continuous; if events are routed to another overlay, that overlay's coordinate map is used. |
| Desktop gap | Drag through an uncovered virtual-desktop gap and onto another display | The selection remains continuous; the gap is transparent in the composed output. |
| Cancel while preparing | Press Escape as soon as the primary overlay appears, before all secondary overlays are ready | The primary overlay closes immediately; any secondary window that finishes opening later is removed without enabling selection or overwriting the cancelled status. The main window is restored. |
| Cancel while selecting | Press Escape before releasing the mouse | All registered overlays close and the main window is restored. |
| Invalid/zero-area selection | Click without creating a non-zero rectangle | No image is saved; overlays close and the main window is restored with an error status. |
| Excessively large selection | Drag across an unusually large virtual-desktop area whose RGBA canvas would exceed 512 MiB | Capture is rejected before allocating the canvas; the app remains responsive and restores the main window with a clear error. |
| Overlay creation failure | Force one display overlay window to fail while other display windows are still opening | Every open task is drained; already-created windows and late-arriving windows are removed, and the main window is restored with an error. |
| Capture failure | Make the capture operation fail (for example, revoke required desktop capture permission) | All overlays close, the main window is restored, and a useful error is shown and logged. |
| App exclusion | Select an area that includes the app's former window location | The main application and selection overlays are not present in the captured image. |
| Repeated use | Complete or cancel several selections in succession | No stale overlay windows remain; each new selection starts with clean state. |

## Platform coverage

Run the full matrix independently on:

- Windows 10/11, including mixed-DPI arrangements. Pay particular attention to native mouse capture and coordinates delivered outside the source window.
- macOS on a multi-display desktop, including displays with different backing scale factors.
- Linux X11.
- Linux Wayland, recording compositor and portal behavior. Do not infer Wayland support from X11 results.

A platform is not considered verified merely because the app compiles or the pure coordinate tests pass. Record any compositor-specific limitations and keep the feature marked incomplete until the relevant interactive cases pass.

## Diagnostic evidence to attach to a test report

- OS/session and display arrangement, including each display's resolution and scale.
- App log covering overlay preparation, selection start/completion/cancellation, and capture result.
- Output image dimensions and a description of any seam, offset, transparency, or scaling issue.
- Whether mouse movement and mouse-up were received by the source overlay or a different display overlay, if observable.

## Current status

The shared desktop-coordinate session, per-display segment calculation, and coordinate edge cases have automated unit coverage. Overlay startup/cancellation/failure cleanup and interactive pointer routing are listed in this manual matrix but have not yet been exercised on real desktop sessions. Verification across Windows, macOS, X11, and Wayland is still outstanding; do not mark the multi-display overlay feature complete until this checklist has been exercised on those platforms.
