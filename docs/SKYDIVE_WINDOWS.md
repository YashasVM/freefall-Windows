# Skydive features in Powerdive for Windows

Compared on December 17, 2026 using OpenAI’s [launch article and videos](https://openai.com/index/meet-skydive/) and [Mac user guide](https://help.openai.com/en/articles/20001745-using-skydive-on-your-mac). This inventory covers public interaction features. It does not imply equal performance.

| Skydive feature | Powerdive on Windows |
| --- | --- |
| Open from any app or the Dock | Use the tray, Ctrl+Alt+Space or Ctrl+Alt+F. Change the shortcut in Settings. |
| Top-center controls | The compact command bar opens at the top center. The panel expands for settings and reviews. A separate status bubble follows microphone levels below the camera during listening. The main window can move. The bubble stays fixed and has no corner docking. |
| Voice and typing | Use the waveform for continuous listening, the microphone for dictation or Ctrl+D in Powerdive to change modes. Say “switch to typing” to stop listening. |
| Mute | Stop listening without quitting. Restart to resume. No separate live mute state. |
| Live speech | The selected speech worker is preloaded. Execution waits for a final transcript after a short pause. Skydive can begin earlier. |
| Screen questions | Ask what is visible. Local inspection reads the foreground window, links and buttons. Hands-free vision uses the selected display or the combined desktop for broader questions. |
| Guidance, pointers, drawings and notes | Say “Show me where…” with the app in front, or select a window and choose Guide. Use “clear drawings” during a spoken guide. Guidance is scoped to a single app and marks expire. |
| Click, type, scroll and navigate | Direct commands use Windows APIs. A selected vision model can perform more complex tasks after desktop consent. |
| Cursor | Powerdive moves the actual Windows cursor for foreground clicks. It does not supply an independent second system cursor. |
| Change direction | Interrupt a hands-free task with a new command. “Click it” and “Do it for me” can use the prior answer. Typed desktop tasks are individually reviewed. |
| Takeover and stop | Move the mouse to interrupt a glide. Use Stop, double Escape during planner actions or the tray. Say “continue” to reassess an interrupted task. |
| Preferences | Settings includes custom planner instructions, cursor speed and shortcut choices. Cursor pace does not set typing or inference speed. |
| Model speed and usage | Choose a ChatGPT profile and refresh usage in Settings. Pick Luna for priority or Terra for standard service when available. The displayed limits are shared Codex windows. Powerdive never rotates profiles when a limit is reached. |
| Feedback and exit | Quit via the tray. No OpenAI product feedback channel is integrated. |

## Start a Windows session

1. Open Settings and choose **ChatGPT plan via Codex**. Select a local profile and choose **Refresh usage**. If necessary, use **Sign in with ChatGPT** and complete the Codex browser prompt. Save your model choice.
2. Use the microphone button to choose OpenAI dictation via Codex or a local model and select a microphone. Leave **Read replies aloud** off for text feedback and continuous listening while Powerdive works.
3. Select the waveform and review desktop sharing. Try “open OBS” or “look for the app named OP something and open it”. Windows matches running programs and registered apps. If several fit, repeat “open” with the name you want.
4. Give a new instruction to redirect an active task. Say “stop” to interrupt the task or “stop listening” to end the session. Use the tray stop command if speech recognition is unavailable.

Local voice diagnostics are off by default. Starting Powerdive with `POWERDIVE_VOICE_DIAGNOSTICS=1` enables storage of audio clips and transcripts. Use **Logs → Clear** to remove prior recordings. Planner history has separate controls.

See [voice and desktop commands](WINDOWS_VOICE_CONTRACT.md) for examples and sharing behavior.
