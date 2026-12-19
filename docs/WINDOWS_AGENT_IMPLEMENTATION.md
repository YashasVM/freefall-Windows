# Windows agent implementation and validation

The [engineering review](WINDOWS_AGENT_AUDIT.md) describes the starting point. This build adds desktop control, quicker feedback and stronger completion checks. Live performance and Premiere compatibility still need measurement.

## Try the local Settings path

In Quick Commands, leave the typed app restriction empty. Type **Open display settings and report the current scale**. The local handler opens the Windows page, checks the foreground heading and looks for a unique scale value. Compare it with the selected display in Settings. Try again with Settings already open on Sound. Ambiguous values should produce no confident reading.

**Open sound settings** also works as a local shortcut. Other recognized destinations include Bluetooth, Wi-Fi, notifications, installed apps, mouse, storage and Windows Update. Matching relies on English labels. This path covers navigation and selected scale readback. Arbitrary changes still rely on UI interaction.

## Try a cross-app import

Use an isolated desktop, a scratch Premiere project and one disposable clip. Keep Explorer and the Premiere Project panel visible side by side. Give the clip a unique name and clear any other selection.

1. Open **Work in a window** and keep **Quick Commands** selected. On multiple monitors choose the desktop that contains both windows, or **All displays**. The latter combines sequential captures, so moving objects can appear at slightly different times.
2. Under **Limit typed AI tasks to selected apps**, Ctrl+click Explorer and Premiere. Refreshing the app list clears the selection. Check it again before submitting.
3. With a vision provider configured, request “Drag sample-01.mp4 from Explorer into the empty Project bin in Premiere once. Verify that exactly one sample-01.mp4 appears there. Stop if uncertain.” Substitute the actual filename. Review the display and input scope before granting Drive access.
4. Inspect the destination independently. A released mouse button or changed frame alone cannot establish that the import succeeded. After interruption or an uncertain response, check the bin before retrying.

The drag checks window and process identity, Explorer item details, system drag thresholds and the destination under the pointer. It cannot prove the full selected file list or read Premiere's internal project state. Cancellation attempts to abort supported Explorer drags before releasing input. Windows applications can still accept a drop during cleanup.

## What runs unattended

Typed app selection restricts direct input by process identity. Screenshots can include everything on the selected displays. The restriction does not isolate applications or constrain indirect effects, files or projects. Leaving it empty allows general desktop input. The listening option **Run unattended** stops at flagged actions. User takeover, Stop and Windows elevation boundaries still apply.

Desktop Drive resolves visible foreground controls through Windows UI Automation and rechecks identity before acting. Confirmed text writes can use direct readback. When local evidence is insufficient, the managed planner can send a fresh screenshot to the selected provider for one separate read-only verification. Inconclusive results remain unverified. A visual verdict can be wrong. Local commands and purely local routine replay stay local.

Progress can extend a task within limits. Duplicate-action guards reduce repeated effects but coordinate matching remains approximate. There is no durable job resumption across restarts or complete per-step recovery for arbitrary apps.

## Performance and remaining validation

Fast and Balanced clicks position immediately. Deliberate retains animation. Desktop control tables can be reused for 200 ms and invalidate on input. Capture reuses conversion storage, reacts faster after actions and bounds settling waits. Codex planning can reuse a thread for up to three successful turns within a task. Verification gets separate context.

Use the [controller benchmark](../benchmarks/README.md) for matched fixture runs and the [OLE fixture](../clients/windows/tests/drag_fixture.ps1) for manual drop checks. Run them on a disposable interactive desktop. Track false successes, duplicate effects, cancellation, intervention and time to verified effect together. The scripted controller benchmark covers cold typed tasks. Warm, voice, live-provider, mixed-DPI and real Premiere trials remain outstanding. The review's speed and reliability targets are unmeasured.
