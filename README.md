# SpeechControl

A small Windows program (~7 MB, Rust) for dictation (speech → text, typed into any program, like Win+H), reading text aloud (text → speech), and voice commands/macros.

## Getting started
Double-click `SpeechControl.exe`. Under **Settings**, enter your Mistral API key and click *Test connection*.

## Dictation
- Point the mouse at a text field in any program, press **Ctrl+Alt+H** and speak. Press again to stop. The text is typed into the field under the mouse. You can change this under *Dictation → Put text* to "where the text cursor already is".
- Or enable "Hold to talk": you talk while holding the hotkey.
- Three modes (*Dictation* tab):
  - **After recording**: the most accurate. Everything is typed in one go when you stop.
  - **Live per pause**: each part between pauses is typed straight away.
  - **Live realtime** (Mistral only): the text appears while you speak.
- **Send word** presses Enter. **Stop word** stops the recording. You can give several alternatives separated by commas, e.g. `send, verstuur, send message`.
- Use "Difficult words" for names and jargon so they are recognised better.

### Command or text?
- Say **command / commando** first and a command always follows: "commando verstuur", "command select all", "commando klik op de stuur knop". An unknown command goes to the agent (you can turn that off).
- Say **write / schrijf** first and the words are always typed literally, until the next command word: "schrijf ik verstuur het morgen".
- These words only count at the start or after a punctuation mark ("the command line" stays text). Saying just "commando" and pausing also works: the next part is then the command.
- *Other speech* (*Dictation* tab) decides what happens without these words: **always text**, **guess** by the command phrases (default), or **guess with AI**, where the AI judges whether e.g. "verstuur" was meant as a command or as part of your sentence.

## Read aloud
Select text in any program and press **Ctrl+Alt+J** (press again to stop). The voice can come from Windows (free, offline), Mistral or OpenAI.

## Voice commands (macros)
*Commands* tab: set a phrase (e.g. "open menu") and the steps that run when you say it:
- **Keys**: `ctrl+shift+s`, or several in a row: `ctrl+a, ctrl+c`
- **Type text**
- **Click position**: click *Capture* and put your mouse on the spot within 3 s
- **Click image**: take a snip of the button with Win+Shift+S and click *Paste*. The program takes a screenshot, finds the button and clicks it. *Find now* lets you test this.
- **Wait**
- **AI click**: describe what to click ("the Send button in VS Code"); the AI finds it on screen.

## AI click and Agent (like OpenAI Skydive)
- **Single click**: while dictating, say `click on …` / `klik op …` (e.g. "klik op de stuur knop bij VS Code"). The program takes a screenshot, finds the element, moves the mouse there and clicks, then takes a second screenshot to check that it worked (and retries once if not).
- **Agent**: press **Ctrl+Alt+K** and speak a task, or say `hey computer …` while dictating. The AI looks at the screen, decides what to click, type or press, checks the result and repeats until the task is done (max steps configurable). Before sending, posting, buying or deleting it asks you to confirm. Press Ctrl+Alt+K again or *Stop agent* to stop it.
- What can be clicked is found in three ways: elements Windows reports (UI Automation, exact names and positions; blue), text read with the built-in Windows OCR (yellow), and icons found with image analysis (magenta). The AI picks a numbered box.
- If nothing matches, it **looks closer**: it finds the right area with a grid, zooms in, and searches that area again for small text and icons. A finer grid is the last fallback.
- **Show the clickable boxes live on screen** (*Agent* tab): the same boxes drawn over the screen your mouse is on, refreshed about every second. You can click through them and they never appear in screenshots.
- With Mistral, `mistral-large-latest` picks the right box much more often than `mistral-medium-latest` (11/11 vs 7/11 in tests). Claude and OpenAI also work.
- Screenshots are sent to the AI provider you chose.

## History
The *History* tab shows every screenshot taken by AI clicks, the agent and image clicks, with the AI's marker of where it clicked. Turn off *Save screenshots permanently on disk* to keep them only in memory (gone when you close the program). Saved ones live in `%APPDATA%\SpeechControl\screenshots`.

## Good to know
- Settings and API keys are stored (unencrypted) in `%APPDATA%\SpeechControl\config.json`.
- Claude (Anthropic) has no speech API, so Mistral, OpenAI and your own OpenAI-compatible server (e.g. local Whisper) are supported.
- If a model name doesn't work, click *Test connection / fetch models* under Settings and pick the right one.

## Building
`cargo build --release` → `target/release/speechcontrol.exe`
