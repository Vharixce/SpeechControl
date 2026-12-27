<img src="assets/logo.png" width="96" alt="SpeechControl logo: a microphone with a mouse cursor">

# SpeechControl

A small Windows program (~7 MB, Rust) for dictation (speech → text, typed into any program, like Win+H), reading text aloud (text → speech), voice commands/macros, and normal AI chat.

## Download and getting started
1. Download **SpeechControl.exe** from the [latest GitHub release](https://github.com/Vharixce/SpeechControl/releases/tag/latest), or use the [direct Windows download](https://github.com/Vharixce/SpeechControl/releases/download/latest/SpeechControl.exe).
2. Double-click `SpeechControl.exe`. Under **Settings**, enter your Mistral API key and click *Test connection*.

## Updates
While SpeechControl is running, it checks the rolling `latest` GitHub release at startup and every six hours. **Settings → Updates** also has a **Check for updates** button. Automatic downloading is enabled by default; you can turn either automatic option off there.

When a newer build is found, the app shows a notification and, with automatic downloading enabled, downloads the official `SpeechControl.exe` asset. The download is checked against the release size, a Windows PE header and the SHA-256 in `latest.json`. Click **Install and restart** when you are ready: the downloaded helper waits for SpeechControl to close, replaces the old executable and starts the new version. Your settings and API keys remain in `%APPDATA%\SpeechControl\config.json`.

The GitHub Actions workflow in `.github/workflows/release.yml` builds and publishes the executable on every push to `master` (and on manual workflow dispatch). The README and the executable are therefore published from the same commit. If no release exists yet, run **Actions → Publish latest Windows executable → Run workflow** once; later pushes update the same rolling release automatically. The `latest` tag is a download channel; the exact source commit is recorded in the release notes and `latest.json`.

The public version increases by 0.1 once per completed task: `1.1`, `1.2`, …, `1.9`, then `2.0`. Cargo stores the same version as `1.1.0`, `1.9.0`, `2.0.0`. The build embeds the two-part version in the executable and `latest.json`, and each push to `master` publishes that version automatically.

## Dictation
- Point the mouse at a text field in any program, press **Ctrl+Alt+H** and speak. Press again to stop. Say "type …" and the text is typed into the field under the mouse; other sentences are commands (see below). You can change this under *Dictation → Where text goes* to "where the text cursor already is".
- Or enable "Hold to talk": you talk while holding the hotkey.
- Three modes (*Dictation* tab):
  - **After recording**: the most accurate. Everything is typed in one go when you stop.
  - **Live per pause**: each part between pauses is typed straight away.
  - **Live realtime** (Mistral only): the text appears while you speak.
- **Send word** presses Enter. **Stop word** stops the recording and the current agent task, and clears the agent queue. You can give several alternatives separated by commas, e.g. `send, verstuur, send message`. (These and the other rare settings live under **Advanced** on the Dictation tab.) In **After recording** mode, speech is evaluated only when the recording ends, so the voice stop is recognized at that point; live modes recognize it during dictation.
- Use "Difficult words" (also under **Advanced**) for names and jargon so they are recognised better.

### Command or text?
Everything you say is a **command**, unless you say **type** first:

| You say | What happens |
|---|---|
| "press enter", "druk op control c", "backspace three times" | the key is pressed |
| "scroll down", "klik op opslaan", "right click the file" | scrolls / clicks |
| "remove all the text", "open a new tab", "open Discord" | AI turns it into keys, clicks or an agent task |
| "can you tell me how this works?" | answered in Chat when informational-question routing is enabled; no PC action |
| "type see you tomorrow" | types *see you tomorrow* |
| "write a short poem about a fox" | the agent creates a poem itself and types that, not the request |
| "select everything, press backspace, then type hello and press enter" | does all four, in that order |
| "oh my god", talking to someone else | nothing; it is never typed |

- **Keys, scrolling and simple clicks are recognised by the program itself**: no AI, no waiting, and "press enter" is never typed. Only right after the write word it is text ("type press enter").
- **Write word**: `type` (the standard) and the words you configure under *Advanced → Write word* always type literally. Typing **stays on across pauses until you say "stop typing"** (also `stop met typen`). Clear local commands still run while typing stays on ("press enter", "send", scroll, your macros); AI clicks and agent tasks stay text — say "stop typing" first for those. A command clearly at the end still runs ("… and then press enter"), the command word `command`/`commando` lets the AI judge the rest, and the stop word ("stop speech control") always keeps working.
- **Create content instead of dictating it**: in the recommended *Everything is a command* mode, built-in alternatives such as `write` and `schrijf` are context-aware. "Write a short poem about a fox" lets the agent invent and type a poem; "type a short poem about a fox" types those words literally. The intent model must explicitly choose the agent; if it is unsure or unavailable, the old literal behavior is the fallback. Ambiguous alternatives therefore need one extra intent-model request; `type` and configured write words do not. This distinction does not change the other command-detection modes.
- **Everything else** goes to a small, fast text model (`mistral-5-nano`, *Agent* tab → *Command model*), about 0.6 s per sentence. Literal dictation can only type words you really said after a write word. For an explicit creative request, the agent may invent the requested content, but never personal details.
- **Informational questions can be answered instead of executed**: under *Advanced → Command detection*, **Informational questions → answer in Chat instead of PC actions** is enabled by default. The same intent request can now choose Chat for explanations, lookups and general questions, including follow-ups such as "how does this work?". Recent chat and a previous voice utterance from up to five minutes earlier, including an earlier recording, supply context; when needed, that previous utterance is included as labeled context in the Chat message and is therefore sent to Mistral and saved with that message. Web queries use only the current question. Explicit keys/simple clicks, the command word and "hey computer" remain PC actions, and uncertainty still favors the PC action. Mixed agent and direct-action sequences run on one worker in order; a stop cancels the agent and every later step. Turn the checkbox off to restore the old behavior. Chat-routed content stays out of "Last recognised text" and the content log.
- **Always conversation**: choose *Advanced → Command detection → Always conversation* to send every dictated message to Chat without typing, keys, clicks, macros or agent tasks. It uses the same Chat history, read-aloud and optional web settings. Stop phrases still stop the AI and, for the configured stop word, the recording; text after a stop phrase is ignored. In this mode chat content also stays out of "Last recognised text" and the content log.
- **command / commando** forces a command, also in the middle of text you are writing. Saying just "commando" or "type" and pausing works too: it applies to the next part.
- "stop", "stop task" and "are you done?" / "ben je klaar?" work without "hey computer". "Hey computer …" always goes to the agent.
- While the AI is busy with a task, new commands and text wait until it is finished.
- Dictating long texts? *Dictation* tab → **Advanced** → *Command detection* → **Always text** types everything, and commands only work after the command word. The other choices recognise command phrases, let AI judge them, or send everything to Chat as described above.

### Always listening
*Settings* tab → **Always listening**: while SpeechControl is running and you are not dictating, it listens for the wake phrase (default `start speechcontrol`) and then starts dictation, like pressing the hotkey. Every pause is sent to your speech provider for recognition, so this uses API credits and audio leaves your PC. Also turn on **Start SpeechControl with Windows**, so the program runs all the time and the phrase always works.

## Chat with the AI
The **Chat** tab is a normal back-and-forth conversation, separate from PC actions. Use it directly or route dictation to it with the informational-question or Always conversation modes:
- Type a message and click **Send**, or click **Voice message**, speak, and click again to send the complete recording. Voice chat can continue for up to 6 turns; after the beep, speak a follow-up or type it in the chat field. **Chat settings → After a chat message, also listen for a spoken follow-up** enables the same behavior for typed and dictation-routed messages after any recording ends.
- The tab shows the conversation history, including the AI's answers. History is bounded to 100 messages and, when **Save chat history locally on this PC** is enabled, stored in `%APPDATA%\SpeechControl\chat.json`. **Clear chat** deletes the visible history, that file, and its backup copies. Turning saving off stops new chat content from being written to `chat.json` or `log.txt`; an existing `chat.json` is kept until **Clear chat**.
- **Search DuckDuckGo for every chat message and show sources** is optional and disabled by default. When enabled, every message is searched: SpeechControl uses DuckDuckGo (Instant Answer, then HTML results), gives the results to the chat model, and displays up to five source titles and clickable URLs. If lookup fails or finds nothing, the answer carries a visible warning instead of invented sources. The web query goes to DuckDuckGo; the conversation and supplied results go to Mistral.
- Ask for explanations, writing, planning, creative ideas, or roleplay. The AI can stay in a requested persona, but does not claim to be human and does not perform or claim PC actions in chat. Use the **Agent** tab for clicks, typing into other programs, and other screen actions.
- **Read chat answers aloud** uses the voice selected under **Read aloud**. Answers routed from dictation wait up to 8 seconds for the recording to end before speaking; if it is still active, they remain silent so echo suppression cannot discard new dictation. **Stop speaking** only silences the voice; **Stop AI** stops current AI work and clears queued chat and agent tasks. Saying **stop** or **stop task** during a chat follow-up also stops the conversation.

## Read aloud
Select text in any program and press **Ctrl+Alt+J** (press again to stop). The voice can come from Windows (free, offline) or Mistral.

## Voice commands (macros)
*Commands* tab: set a phrase (e.g. "open menu") and the steps that run when you say it:
- **Keys**: `ctrl+shift+s`, or several in a row: `ctrl+a, ctrl+c`
- **Type text**
- **Click position**: click *Capture* and put your mouse on the spot within 3 s
- **Click image**: take a snip of the button with Win+Shift+S and click *Paste*. The program takes a screenshot, finds the button and clicks it. *Find now* lets you test this.
- **Wait**
- **AI click**: describe what to click ("the Send button in VS Code"); the AI finds it on screen.

## AI click and Agent (like OpenAI Skydive)
- **Single click**: while dictating, say `click on …` / `klik op …`, `double click …` or `right click …` (e.g. "klik op de stuur knop bij VS Code"). Say "click here" / "klik hier" to click where the mouse already is. The program takes a virtual-desktop screenshot of **every monitor**, finds the element, moves the mouse there and clicks, then takes a second screenshot to check that it worked (and retries once if not).
- **Agent**: press **Ctrl+Alt+K** and speak a task, or just say it while dictating ("open Spotify and play jazz"; `hey computer …` also works). The AI looks at **every monitor**, decides what to click, hover, type or press, checks the result and repeats until the task is done (max steps configurable). Before sending, posting, buying or deleting it asks you to confirm. Press Ctrl+Alt+K again, click *Stop task*, or say **stop task** / **stop speech control** while dictating or answering a question. The voice phrases stop immediately and clear the queue; **stop speech control** also stops the recording.
- **Ordered lists and conditions**: the agent keeps an ordered checklist with an observation and progress update after every decision. It can hover without clicking (`move`/`hover`), wait for a tooltip, record its text, and click only when the condition is visible in the current screenshot. For example: "hover over every Discord server from top to bottom, read the tooltips, and click the one whose tooltip says 'el pistola'". It executes one action per step and tracks items by description and position, not old box numbers. Long lists may need a higher *Agent → Behaviour → Max steps per task* (adjustable up to 100).
- **Task memory and screenshot checks**: during the same program session, the agent remembers up to three earlier tasks with their outcomes, actions and sanitized model answers. Thus "make a new document" followed by "write a poem in that document" supplies the earlier document as context. Memory is historical, not proof: the agent must verify the referent on the current screen, and an earlier approval never approves a new sensitive action. Typed content and user answers are omitted from cross-task answer memory. Old task screenshots are not reused.
- Before every new agent action, the model receives the previous compressed screenshot and the latest screenshot, each with an adjacent role label and a capture-time cursor marker when the cursor is visible, plus the previous decision answers. It must record the verified result before choosing the next action. If the previous step was only a question, refusal or failed search, the image is labeled as a no-action step so the model does not invent a change. After a task ending in hover or scroll, the mouse returns to its pre-task position to avoid clicking an inspected element during later dictation. Active-task answer history and all memory sections have size limits; older entries can be omitted when those limits are reached.
- What can be clicked is found in three ways on **every monitor**: elements Windows reports (UI Automation, exact names and positions; blue), text read with the built-in Windows OCR (yellow), and icons found with image analysis (magenta). Detection runs separately per monitor for accuracy; the images sent to the AI are composited at their real relative positions, with black gaps between monitors. The AI picks a numbered box and the program converts it back to the correct global Windows coordinates.
- If nothing matches, it **looks closer**: it finds the right area with a grid, zooms in, and searches that area again for small text and icons. A finer grid is the last fallback.
- **Giving up**: if it has not found what you are looking for within 10 seconds (*Agent* tab → *Give up if not found within*), it stops searching and says so, instead of keeping on zooming and retrying.
- **Show the clickable boxes live on screen** (*Agent* tab): the live overlay still follows only the screen your mouse is on, refreshed about every second while the screen changes (when nothing changed it skips the work), 67% transparent. The agent and AI-click model itself sees all monitors. You can click through the overlay and it never appears in screenshots.
- **Speed** (*Agent* tab, Mistral): *Fast* uses only the fast model (default `mistral-5-flash`); *Accurate* uses the accurate model (`mistral-large-latest`) to find things and the fast model to check clicks. In a test with 14 targets on one screen, `mistral-5-flash` picked 14/14 correctly in about 1.3 s, `mistral-large-latest` 14/14 in about 3.7 s, and `mistral-small-latest` and `mistral-medium-latest` 11/14.
- Mistral limits requests **per model** for your whole account (extra API keys don't help). On a basic tier `mistral-large-latest` allows about 18 requests a minute, `mistral-5-flash` about 41. When you go over, Mistral makes you wait instead of giving an error, so every AI request has a time limit (20 s, then one retry of up to 45 s).
- The agent gets the numbered boxes in the same question in which it decides what to do, so a click step needs one AI request instead of two. Screenshots for the History tab are saved in the background.
- Virtual-desktop screenshots containing all monitors are sent to the AI provider you chose.

### Talking with the AI
- **It talks while it works** (*Agent* tab → *Talking*): it repeats your task, says what it sees and does at every step, tells you when it can't find something, and reads the result. Choose *Everything*, *Only questions, problems and results* or *Nothing*. It speaks Dutch or English, whichever you used, with the voice from the *Read aloud* tab.
- **It asks** when something is unclear, can't be found, or needs information only you have (it never guesses names, phone numbers or message text). After the beep you just answer; it stops listening when you are quiet. You can also click Yes / No / Skip or type the answer in the program. Before sending, posting, buying or deleting it asks permission: only a clear "yes" counts, and no answer means no.
- **Status on screen**: a small panel above the taskbar, always on the screen where your mouse is. Green = ready for the next task, blue = busy (with step and time), orange = waiting for your answer, red = listening. You can click through it (except when it asks something) and the AI doesn't see it.
- **Next task while it is busy**: it goes into a queue and starts by itself. Say `hey computer, are you done?` (`ben je klaar?`) to hear what it is doing, or `hey computer, stop` to stop and clear the queue. Ctrl+Alt+K also stops it.
- **The microphone is ignored while the AI talks**, otherwise it would hear itself through your speakers. If you use headphones you can turn that off and keep dictating, including saying **stop task** while it speaks. Pressing a record hotkey always silences the AI first.

## History
The *History* tab shows every screenshot taken by AI clicks, the agent and image clicks, with the AI's marker of where it clicked. Turn off *Save screenshots permanently on disk* to keep them only in memory (gone when you close the program). Saved ones live in `%APPDATA%\SpeechControl\screenshots`. **Forget agent tasks** clears the separate cross-task context immediately; all agent task memory otherwise disappears when SpeechControl closes. Conversation history is separate and lives in the **Chat** tab (see above).

## Good to know
- Settings and API keys are stored (unencrypted) in `%APPDATA%\SpeechControl\config.json`.
- Speech recognition works with Mistral or your own OpenAI-compatible server (e.g. local Whisper); the AI models (screen, commands) are Mistral.
- Using several monitors means more screenshot, UI Automation and OCR work per agent step. The composite is scaled for the model, so very small text can require the existing zoom/search fallback. If one monitor cannot be captured, SpeechControl logs a warning and continues with the others; only when no monitor can be captured does the agent stop. The model is told when monitors are missing.
- Before/after screenshot checks send one additional compressed image per agent decision, so complex tasks use more API input, time and credits than a current-screenshot-only request.
- If a model name doesn't work, click *Test connection / fetch models* under Settings and pick the right one.
- Rarely used settings are collapsed under **Advanced** sections (Dictation, Settings and Agent tabs) so the main tabs stay short. The write word and command word can be changed there too.
- **After recording** stops itself after 60 minutes (memory limit); the live modes have no such limit.

## Building
The version scheme starts at `1.1`. Once per subsequent completed task, before building, increment the version:
`python assets/bump_version.py`

Then run `cargo test` and `cargo build --release` → `target/release/speechcontrol.exe`.
Use `python assets/bump_version.py --self-test` to check the 0.1 increments and the `1.9` → `2.0` rollover without changing files.

The build embeds the two-part public version and the current Git commit for update comparison; CI sets `SPEECHCONTROL_BUILD_COMMIT` to the exact commit being published.

The icon and logo are drawn by `python assets/make_icon.py` (needs Pillow); change the colours or shapes there.
