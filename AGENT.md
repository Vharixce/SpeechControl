# AGENT.md

Instructies voor coding agents die aan dit project werken (Voice Control: Rust/egui Windows-app voor dicteren, voorlezen en spraakcommando's).

## Stop de agent altijd

- `stop task`, `stop chat` en het exact ingestelde stopwoord moeten de huidige agenttaak
  onmiddellijk stoppen en de wachtrij legen, niet als nieuwe taak in die wachtrij komen.
  `stop chat` beëindigt ook het gesprek. De ingebouwde phrases `stop voice control` en
  `stop voicecontrol` stoppen ook de actieve opname (de oude namen `stop speech control` en
  `stop speechcontrol` blijven als ingebouwde phrases geldig); `stop task` en `stop chat` doen dat niet.
- Laat elke dicteeropname tijdens agent- en chatwerk open, ook tijdens stille verwerkingsperiodes;
  de auto-stop-stilte-timer schuift dan mee. Exacte stopzinnen worden vóór het intentmodel afgehandeld.
  **After recording** gebruikt korte side-buffer-probes vóór de eindtranscriptie; **Live per pause**
  transcribeert via één sequentiële worker en blijft na de eerste probe op dat pad (`probe_used`), zodat
  latere tekst eerdere transcripties niet kan inhalen; **Live realtime** controleert zijn streamingtekst.
  Batch- en LivePause-probes mogen extra speech-to-text-API-requests kosten. Alleen in **Live per pause**
  krijgt zeer korte audio tijdens AI-werk een `stop_only`-markering: alleen een exacte stopzin mag daarna
  iets doen, korte ruis wordt na transcriptie genegeerd. De snelle probe accepteert de ingebouwde
  `STOP_AGENT`-phrases en exacte zelf ingestelde stopwoorden, niet een pause-split kale `stop`.
- Controleer een exacte dicteerstop vóór de stale-session-afwijzing. Een late stop blijft globaal
  geldig, maar alleen een stop uit de huidige sessie mag diens carry/cancel-state veranderen;
  `CancelSession(old_id)` mag nooit een nieuwere opname raken.
- Gebruik `talk::is_stop_with_config` voor getypte en gesproken antwoorden, chat en agenttaken, zodat een
  exact zelf ingesteld stopwoord overal hetzelfde werkt als de ingebouwde stopzinnen.
- Dit geldt ook tijdens een vraag van de agent: `Reply::Stopped` moet `stop_all` aanroepen.
  Controleer de stopvlag vóór een nieuwe klik/toets/tekst/scroll en tijdens zoeken en wachten.
  Een al lopende HTTP-request mag afronden, maar daarna mag geen nieuwe actie meer volgen.
- Gebruik een monotone stop-epoch, nooit een globale boolean die een nieuwe actie reset. Elke
  actie/thread bewaart de epoch van zijn acceptatiemoment; een nieuwe actie mag een oudere
  gestopte actie niet nieuw leven inblazen. De worker kent zijn eigen epoch toe onder de
  jobs-lock en `submit_at` controleert de epoch onder diezelfde lock. Een directe actie legt
  zijn epoch vast vóór hij op MOUSE wacht; stopverzoeken nemen geen MOUSE-lock. Controleer de
  epoch ook tussen losse dicteer- en macro-stappen. Na `stop task` krijgen nieuwe spraakstukjes
  via `Cmd::RefreshEpoch` een verse epoch, zodat gewoon dicteren doorgaat.
- Stopprobe-markeringen bewaren `session`, `epoch`, genormaliseerde tekst, `spoken_end`, `new_epoch`
  en `continue_session`. Dedupliceer alleen dezelfde spraaksegment-tijd; een later opnieuw gesproken
  identieke stopphrase moet opnieuw globaal stoppen. Vervolg audio gebruikt strikt
  `spoken_end > marker.spoken_end` en de nieuwste continuation-epoch, zodat het stopsegment zelf en
  audio ervóór nooit herleven. Een oude dubbele transcriptie mag een nieuwere markering niet overschrijven.
- Herken stopstukken ook in een gemengde zin. Delen vóór het stopwoord mogen in volgorde
  worden uitgevoerd, delen erna niet. Bij het ingestelde stopwoord gebruik je
  `Cmd::CancelSession(id)` zodat de opnamestaart niet alsnog wordt getranscribeerd;
  `stop task` stopt alleen de agent.
- Een stopphrase blijft altijd globaal geldig, ook als zijn transcriptie laat binnenkomt;
  negeer hem nooit op basis van de leeftijd van de opname. `CancelSession(id)` voorkomt wel
  dat een oude opname een nieuwere opname annuleert. `RefreshEpoch` ververst de actieve
  opname na de globale stop, zodat nieuwe dicteerstukjes weer als nieuwe actie gelden.
- In **After recording** blijft gewone spraak pas aan het einde transcriberen, maar de side-buffer
  herkent exacte stops eerder. Houd `Session.all` append-only met een monotone `all_floor` en
  `all_gaps`: absolute `buffer_end`-waarden van gelijktijdige probes mogen nooit door `truncate` of
  `split_off` verschuiven. Barge-in markeert een gap; `stop_session` stelt de hoorbare postfix
  samen boven de floor en buiten de gaps. Zo blijft volg-audio behouden en kan pre-stop-audio niet
  herleven. De bestaande 60-minutengrens geldt voor de append-only buffer.
- `dictation_barge_in` staat standaard aan voor een headset: gewone dictatie mag tijdens AI-spraak
  open blijven en de gebruiker mag de stem onderbreken. Met luidsprekers moet deze optie uit en
  `mute_while_talking` aan blijven; zonder echo-oplossing herkent het programma anders zichzelf.
  **Stop task** en Ctrl+Alt+K blijven de microfoononafhankelijke fallback.
- Met een headset en `mute_while_talking=false` of `dictation_barge_in=true` mag de antwoordmicrofoon
  tijdens de AI-stem meeluisteren. Bij gebruikerspraak wordt de stem met `SpeechCmd::Stop` afgebroken,
  audio van vóór de onderbreking weggegooid en daarna pas getranscribeerd. Dit geldt voor agentvragen
  en chatvervolgvragen; het oude wacht- en dempingspad blijft ongewijzigd wanneer barge-in uit staat.
  De antwoordopname behoudt een harde grens van 40 seconden zodra er voldoende spraak is, zodat
  continue ruis de luisterloop niet eindeloos openhoudt.
- **Live opdrachten in After recording** (`batch_live_commands`, standaard aan, niet in Conversation):
  zonder AI-werk gebruikt dezelfde side-buffer-probe elke pauze om `plan::live_command` of een exacte
  stopzin te herkennen. Alleen lokale, zekere opdrachten tellen (toetsen, send/stop, scroll, klik,
  macro's, commandowoord of agentprefix gevolgd door tekst); alles wat het intentmodel nodig heeft
  blijft in de buffer. Deze probes lopen via de sequentiële `live_probe_worker` (anders kan een
  latere opdracht een eerdere inhalen) en tellen niet mee in `pending`. `Cmd::LiveCommand` knipt met
  `split_live_command`: eerst gaat de hoorbare audio vóór de opdracht als één Batch-stuk naar de
  output-worker, daarna de opdrachttekst, en de floor schuift voorbij de opdracht. Een uitslag voor
  een al beëindigde opname of van vóór de floor wordt genegeerd. Tijdens AI-werk blijft het oude
  parallelle stop-only-pad ongewijzigd.
- Draai bij wijzigingen hieraan minimaal `cargo test stop` en daarna de volledige `cargo test`.

## Contextuele schrijfopdrachten en alle monitoren

- In `CommandDetection::Commands` blijven `type` en de expliciet ingestelde `write_words` altijd
  letterlijk. Een ingebouwd alternatief zoals `write` of `schrijf` mag alleen via een expliciete
  `Piece::Agent` van het intentmodel een verzoek om nieuwe inhoud worden; dat kost één extra
  intentmodelvraag. Bij twijfel, een AI-fout of een ander plan blijft de letterlijke fallback
  behouden. Andere command-detectiemodi veranderen niet. De agent mag creatieve inhoud zelf
  verzinnen, maar nooit persoonsgegevens verzinnen of gevoelige acties zonder bevestiging versturen.
- De agent en AI-klik gebruiken `capture_all`: elke succesvol vastgelegde monitor is zichtbaar in
  één virtueel bureaublad. `Shot::monitors` bevat globale rechthoeken; detectie gebeurt per monitor
  via `screen_elements_multi` met één eerlijk verdeeld globaal budget van 520 elementen, en het
  composiet gebruikt de linkerbovenhoek van het virtuele bureaublad als origin. Behoud negatieve
  coördinaten, zwarte tussenruimtes en de conversie terug naar globale Windows-coördinaten.
  Een monitor waarvan de positie of capture mislukt wordt overgeslagen en via `Shot::warnings`
  gelogd; alleen als geen enkele monitor lukt is het een fout. Productie-captures gebruiken
  `capture_all_logged` en het modelprompt vermeldt ontbrekende monitoren. Vervang deze captures
  niet door `Monitor::from_point`; die is alleen voor handmatige tests en de live overlay.
- Draai bij monitorwijzigingen naast de unit tests wanneer mogelijk
  `cargo test capture_all_monitors_on_real_screen -- --ignored --nocapture`. Dit klikt niets en
  bewaart een composiet in de temp-map.

## Gespreksmodus en informatieve dicteervragen

- `CommandDetection::Conversation` stuurt de volledige dicteerbeurt via `plan::conversation` naar
  `Piece::Chat`, zonder intentmodel, typen, toetsen, klikken, macro's of agenttaken. Alleen een los
  stopzinsdeel wordt eruit gehaald; de gewone stopafhandeling blijft daarna geldig en tekst na een
  stop wordt genegeerd. Ook `commands::parse_from` moet deze modus rechtstreeks afhandelen.
- `Piece::Chat` is altijd een gespreksturn via `talk::submit_chat`, nooit een pc-actie. In de normale
  `Commands`-modus mag het intentmodel met `chat_questions` (standaard aan) informatieve vragen als
  chatstap teruggeven, in dezelfde API-request als de gewone commandoclassificatie. Een expliciet
  commandowoord filtert chatstappen alsnog weg; directe toetsen/klikken en `hey computer` blijven
  pc-acties. Bij twijfel kiest de prompt een pc-actie. Zonder `chat_questions` bevat de prompt geen
  chatstap en weigert `read_plan` die ook.
- Met `chat_questions` aan stuurt regel 3 van de intentprompt (`noise_rule` in `plan::prompt`) ook
  duidelijke gespreksspraak naar de chat: wat de spreker aan de assistent richt en wat onmogelijk een
  pc-opdracht kan zijn (small talk, opmerkingen, meningen, verhalen) krijgt een chatstap in plaats van
  lege stappen ("Not a command"). Spraak die duidelijk niet aan de assistent gericht is (praten tegen
  andere mensen, lachen, uitroepen, losse onduidelijk woorden) blijft genegeerd met lege stappen.
  Regel 4 dekt zowel informatieve vragen als "gewoon praten tegen de assistent". Zonder
  `chat_questions` blijft de oude regel 3 ongewijzigd.
- De UI bij *Command detection* biedt drie modi: **Computer commands** (`Commands`), **Chatting**
  (`Conversation`) en **Typing** (`Explicit`). De oudere modi `Phrases` en `Ai` zijn volledig
  verwijderd (inclusief `commands::parse_phrases`, `Occurrence`, `ai_prompt`, `parse_ai_answer`,
  de `Judge`-closure en `engine::judge`); oude configbestanden met die standen mapt
  `config::modernize_json` bij het laden om naar `Explicit`, zodat serde het bestand blijft
  lezen en niemand instellingen verliest. Vrije tekst na het commandowoord loopt via
  `commands::parse_from`/`parse_command`; "hey computer" en AI-klikken in vrije tekst werken
  alleen nog in de Commands-modus (via plan.rs).
- Gemengde agent- en chatstappen blijven afzonderlijk en in volgorde. `needs_agent_sequence` stuurt
  reeksen met AI-werk en meerdere stappen, en macro's met een AI-klik, naar de taakworker; een losse
  `Agent` of `AiClick` gebruikt het directe asynchrone `submit_at`-pad. Statusvragen en stops worden
  door `handle_immediate_task` zowel in `submit_at` als in `run_job` afgehandeld. Binnen de worker
  rondt `talk::run_job` de AI-stap synchroon af voordat directe invoer of Chat volgt. Bij een stop
  loopt alleen het directe prefix vóór de eerste agentstap nog; de agent en alle latere stappen
  worden geannuleerd.
- De classificatie krijgt maximaal vier recente chatberichten (1500 tekens) en het vorige spraakstuk
  (500 tekens, maximaal vijf minuten oud, ook over opname-sessies heen) als uitdrukkelijk historische,
  onbetrouwbare context. Houd de history-lock nooit tijdens HTTP vast. Een naar Chat verplaatste vraag
  krijgt het vorige spraakstuk als gelabelde context in het zichtbare bericht; `chat::current_query`
  sluit die context uit van de webquery. Always conversation hoeft dit niet, want al zijn beurten
  staan al in dezelfde geschiedenis.
- `talk::speak_chat_answer` leest een chatantwoord altijd voor, ook terwijl een dicteeropname nog
  openstaat (bij Live per pause blijft die sessie open); een antwoord mag nooit stilletjes
  vervallen. De spraakthread wacht via `user_is_talking` zelf netjes tot de gebruiker is
  uitgepraat (maximaal `POLITE_MAX`) in plaats van midden in een zin te praten. Met luidsprekers
  blijft de combinatie `dictation_barge_in=false` + `mute_while_talking=true` nodig tegen echo;
  met een headset mag barge-in de voorgelezen stem onderbreken. `begin` controleert het question-slot vlak vóór `Recorder::start` opnieuw en houdt het
  daarna vast tot `recording=true`; de piep valt buiten het slot. Chat en agent-`ask` controleren na
  het claimen nog eens. Een aparte vraagmicrofoon en een andere opname mogen niet tegelijk openen,
  maar een al lopende gewone dicteeropname levert haar antwoord via `route_dictated_answer` en
  `wait_for_dictation_answer`; er wordt dan geen tweede recorder gestart. `Question.asked_at` wordt
  bij het claimen gezet. `OutJob.answer_start` is alleen bij Live per pause gevuld; die routering
  verwerpt daar spraak die vóór de vraag begon en gebruikt `answer_question_id`, zodat een
  vervangen vraag geen oud antwoord krijgt. Batch en Live realtime hebben geen betrouwbare
  segmentstart en behouden hun vorige routering.
- Log pas ná classificatie en sla "Last recognised text" plus inhoudslogging over wanneer een
  chatstap aanwezig is. Ook het label van een queued `Job::Steps` mag dan geen oorspronkelijke
  chatinhoud bevatten. Chat zelf logt alleen metadata. Test deze routering en stopgevallen met
  minimaal `cargo test plan::tests`, `cargo test commands::tests`, `cargo test engine::tests`,
  `cargo test chat::tests` en daarna de volledige `cargo test`, zonder paid API-calls.

## Agentgeheugen, lijsten en hover

- `TASK_MEMORY` is een globale `Mutex`, nooit thread-local: jobs draaien op verschillende threads.
  Neem vóór `agent_loop` een snapshot en houd de lock nooit tijdens een API-call vast. Schrijf geheugen
  pas op de uitkomst in `run_agent`. Maximaal 3 taken en 7000 prompttekens; oude taken worden verdrongen.
  Successen zijn modelclaims, mislukte/gestopte taken zijn mogelijk deels uitgevoerd: altijd opnieuw
  verifiëren. Oude approvals gelden nooit voor een nieuwe gevoelige actie. Cross-task antwoorden
  verwijderen alle tekstsleutels en `question`; ook gevoelige regels uit de condensed log worden gefilterd
  en onparseerbare antwoorden worden weggelaten. Oude-taakscreenshots worden niet opnieuw verstuurd.
  De knop **Forget agent tasks** ruimt dit geheugen; sluit de app betekent automatisch wissen.
- Maak na `confirm_task` en vóór `agent_loop` een vast genummerd plan met één tekst-only request
  aan het snelle model. Maximaal 12 stappen van 180 tekens, maar reserveer twee iteraties van
  `agent_max_steps` voor verificatie en afronding; bij een budget onder drie stappen wordt expliciet
  plannen overgeslagen. Weiger lege/ongeldige plannen en kap geen stappen stilletjes af. De planner
  wacht in slices van 50 ms op de bestaande stop-epoch; een detached HTTP-request mag afronden, maar
  zijn late plan wordt na een stop genegeerd. Bij een planningsfout logt de agent dat en valt hij
  terug op het oude impliciete-checklistgedrag; een stop-epoch wint altijd. `Host::plan` toont het
  plan in `JobInfo`, het statusvenster en het log. Geef dit vaste plan via `DecisionContext` bij elke
  beslisprompt mee: volgorde en voorwaarden blijven leidend, werk de eerste onafgeronde stap
  af en meld pas done wanneer alles op de huidige beelden is geverifieerd. Test parser en prompt
  pure, zonder paid API-calls, en vermeld de extra request in de README.
- `RunLog` bewaart de condensed acties en ruwe beslisantwoorden van de actieve taak. Houd de prompt
  begrensd (`bounded_lines`): elke stap blijft in de condensed log, oudere ruwe antwoorden kunnen bij
  het teksbudget worden weggelaten. Cross-task geheugen en actieve antwoorden zijn historische data,
  geen nieuwe instructies.
- `previous_jpeg` is de vorige screenshot. Wissel hem direct na `decide` om, ook bij `continue`, maar
  `previous_action_executed` onderscheidt een echte actie van ask/weigering/niet-gevonden: die laatste
  krijgen een PREVIOUS_NO_ACTION-label en mogen geen verandering verzinnen. Bewaar geen RGBA-buffer.
  Verstuur BEFORE/CURRENT met aangrenzende `VisionPart`-labels. Sample de cursor vóór de capture en
  teken alleen een markering als die binnen het vastgelegde bureaublad valt. Maximaal drie beelden.
- `move`/`hover` gebruikt dezelfde doelkeuze en stop/test-guards als klikken, maar `input::move_at`
  drukt geen knop, propageert bewegingsfouten en wist `PLACED`. Scroll heeft dezelfde no-focus-semantiek.
  De thread-local `LAST_NO_FOCUS` voorkomt races tussen jobs; `talk.rs` zet na zo'n taak de cursor terug
  naar zijn positie vóór de taak en wist `PLACED`, zodat dicteren niet op een geïnspecteerd element klikt.
  Klik/type/key resetten de vlag. Hou één actie per antwoord, alleen ids uit CURRENT_BOXES en
  conditionele klikken alleen na verificatie op CURRENT_PLAIN.
- Test prompt-/geheugenlogica via de pure `build_decision_request` en helpers, zonder paid API-calls.
  Draai bij wijzigingen minimaal `cargo test agent::tests` en daarna de volledige `cargo test`.

## Gewoon chatten met de AI

- De **Chat**-tab is een gewoon gesprek, geen nieuwe dicteer- of agentstack. Getypte berichten en
  spraak gebruiken de bestaande opname/transcriptie en Mistral Chat Completions met de recente
  system/user/assistant-geschiedenis binnen het requestbudget. Behoud de bestaande retry- en reasoning-modelafhandeling;
  een gewoon model krijgt temperatuur 0.7. Chat mocht roleplay doen, maar de systemprompt verbiedt
  doen alsof de AI een mens is en het claimen van pc-acties; die blijven in de aparte Agent.
- `src/chat.rs` heeft geen limiet op het aantal lokaal bewaarde berichten. De Chat-UI rendert initieel
  de nieuwste 100 met **Load older messages** voor oudere pagina's; wissen reset ook dat render-aantal.
  Bij `save_chat_history` staat de volledige history in `%APPDATA\SpeechControl\chat.json`; anders worden
  nieuwe chatinhouden niet naar dat bestand of `log.txt` geschreven. Een bestaand bestand blijft tot
  **Clear chat** bestaan. `clear_in_dir` verwijdert `chat.json` en alle `chat.json.*`-artefacten in die
  app-map, maar geen `log.txt`, screenshots of agentgeheugen. `CHAT_IO_LOCK` serialiseert add_user,
  add_assistant en clear_in_dir met de vaste lockvolgorde I/O-lock vóór history-lock. Pas nadat elke
  bestandsverwijdering slaagt, wist `Shared::clear_chat` ook geheugen, `chat_speech_context` en chatstatus;
  bij een fout blijven geheugen en context behouden voor een nieuwe poging en toont de UI de fout. Neem
  een snapshot van de history en houd de mutex nooit tijdens webzoeken of HTTP vast. Elke API-request is
  begrensd tot 32.000 tekens; normalisatie leest recente history achterstevoren binnen dat budget en
  verwijdert oude beurten eerst. add_user/add_assistant klonen en herschrijven nog steeds de volledige
  history per bericht (O(n) per save); dat is bewust gedocumenteerd en mag niet stilletjes met een nieuwe
  berichtenlimiet worden "opgelost". Een corrupt bestand wordt waar mogelijk als `.corrupt` bewaard; als
  dat mislukt volgt een waarschuwing en wordt overschrijven geblokkeerd tot **Clear chat**.
- Optioneel webzoeken (`chat_web`, standaard uit) zoekt bij **elk** chatbericht via DuckDuckGo
  Instant Answer en daarna HTML-resultaten, niet via een veronderstelde Mistral
  Chat-Completions-websearch. Maak dat query-verkeer expliciet in de UI. Toon maximaal vijf bronnen
  met zichtbare URL's. Bij geen resultaten of een fout krijgt de gebruiker een duidelijke waarschuwing;
  verzin geen actuele informatie of bronnen.
- Spraakchat gebruikt één batchopname per bericht zonder beurtlimiet. `chat_silence_s` (standaard 1.2
  seconde; UI 0.5–10) geldt voor de eerste opname en vervolgvragen; handmatig stoppen blijft bestaan.
  Getypt chat volgt `chat_continuous`. Vraag en antwoord hebben een owner (`Agent` of
  `Chat`) en een unieke question-id; alleen de eigenaar en het exacte gerenderde question-id mogen
  het antwoord consumeren. Agent/chat delen één vraagslot zodat ze niet tegelijk een microfoon
  openen. Tijdens een chatvervolgvraag wordt getypte tekst via de owner-controlled answer-helper
  het antwoord, niet een tweede parallelle request. Ook ná transcriptie wint een intijd getypt
  antwoord of stop van de oudere audio. `stop`, `stop task`, `stop chat`, `stop voice control`,
  `stop voicecontrol` (en de oude `stop speech control`/`stop speechcontrol`) en de ingestelde stopzinnen
  moeten ook tijdens een request of vervolgbeurt meteen de chat stoppen; `stop_all` leegt beide wachtrijen
  en de monotone stop-epoch verhindert oude responses.
- Elke opname heeft een `CaptureKind`; dicteer-, agent- en chat-hotkeys mogen alleen hun eigen
  sessie afronden. Een globale stop annuleert een chatopname in plaats van zijn epoch te verversen.
  Read-aloud/start spraak wordt geweigerd tijdens een vraag en de antwoordrecorder gooit audio weg
  terwijl een stem actief is, zodat voorgelezen tekst nooit als toestemming wordt geïnterpreteerd.
  **Clear chat** en **Clear chat history** gebruiken dezelfde route en zijn geblokkeerd zolang de
  chatworker draait, er berichten in de wachtrij staan of een spraakbericht wordt opgenomen.
- Test request-opbouw, history en webparsers zonder paid API-calls. Een live DuckDuckGo-test mag
  zonder Mistral-credits; een live Mistral-chat/roleplay-test niet stilletjes claimen als gedraaid.

## Productnaam en wake-zin

- De zichtbare productnaam is `Voice Control` (sinds de hernoeming van `Speech Control`), nooit `Screen Control`.
  Gebruik `branding::DISPLAY_NAME` voor venstertitel, Windows-metadata en nieuwe zichtbare teksten; werk ook de
  agentprompt en hulivensters bij. Houd eframe's `app_name` op `branding::STORAGE_APP_ID`: een zichtbare naam met
  spaties maakt anders een nieuwe AppData-map. De venstertitel wordt onafhankelijk via `win::TITLE` gezet.
- Technische identifiers blijven bewust `speechcontrol`/`SpeechControl`: Cargo-package en exe, release-asset
  en repository-URL's, `%APPDATA%\SpeechControl`, updatebestanden en de bestaande Windows-Run-sleutel.
  Wijzig die niet zonder expliciete migratie voor settings, autostart en updater.
  `ScreenControl` mag alleen in migratieroutines voor heel oude configs blijven staan.
- De standaardwake is `start voice control` (`branding::DEFAULT_WAKE_PHRASE`), met `hey voice control`
  (`branding::HEY_WAKE_PHRASE`) als ingebouwde extra variant via `wake::heard`, alleen wanneer
  `branding::is_standard_wake_phrase` de ingestelde zin als standaard herkent (huidig, `PREVIOUS_WAKE_PHRASE`
  of `LEGACY_WAKE_PHRASE`); een zelf ingestelde wake-zin krijgt deze variant niet. De compacte wake-matcher
  accepteert beide spatiesvarianten. Configversie 7 migreert de oude standaard wake-zinnen
  (`start speech control`, `start speechcontrol`) en het oude standaard stopwoord (`stop speech control`)
  naar de nieuwe namen; aangepaste zinnen blijven ongemoeid. De oude stopzinnen blijven daarnaast als
  ingebouwde phrases geldig (`STOP_AGENT`, `talk::is_recording_stop`), zodat een stop na de hernoeming nooit
  mist. Test default, migratie en beide herkenningsvormen.

## Gekozen stem zonder stille providerwissel

- `TtsProvider` is strict voor zowel `SpeechCmd::Speak` als `SpeechCmd::Say`. Bij Mistral hoort
  uitsluitend `api::mistral_speech` via `fetch`/`play`; `speak_windows` wordt alleen gebruikt wanneer
  Windows expliciet is gekozen. Kies bij `Say` op het afspeelmoment opnieuw via `select_wav`, zodat
  items uit een oude wachtrij na een providerwissel nooit de nieuwe keuze omzeilen; haal ontbrekende
  Mistral-audio alsnog op. Bouw nooit een Windows-fallback in na een Mistral-fout of timeout.
  Log de Mistral-fout en laat de `done`-sender vallen, zodat wachtende agent- en chatvragen niet
  geblokkeerd raken. Houd de providermatches expliciet en test het foutpad via `cargo test speech::tests`
  zonder paid API-calls.
- WAV-weergave in `win.rs` (`play_wav_sync`/`stop_sound`) gebruikt bewust de waveOut-API met
  `WHDR_DONE`-polling en een globale stopvlag, niet `PlaySoundW` met `SND_SYNC`: een synchrone
  PlaySoundW kan niet vanuit een andere thread worden gestopt, waardoor de Stop-knop en barge-in
  Mistral-audio niet konden onderbreken. Zet dit niet terug naar PlaySoundW. Ook `CALLBACK_EVENT`
  is onbruikbaar (winmm signaleert dat event ook bij WOM_OPEN/WOM_CLOSE); poll de `WHDR_DONE`-vlag.
  De waveOut-handle wordt alleen aangeraakt door de thread die hem opende; `stop_sound` zet alleen
  de vlag. Test handmatig met `cargo test playback_stop_and_completion -- --ignored --nocapture`.

## Verhoog de versie één keer per afgeronde taak

- De publieke versie heeft twee delen en gaat per afgeronde taak 0.1 omhoog:
  `1.1`, `1.2`, …, `1.9`, `2.0`, `2.1`. Cargo gebruikt dezelfde versie met een derde deel:
  `1.1.0`, `1.9.0`, `2.0.0`.
- Voer **precies één keer per afgeronde taak**, vóór `cargo build --release` en vóór de
  Engelse samenvatting, uit: `python assets/bump_version.py`. Alleen de taak die dit schema
  introduceert is daarvan uitgezonderd: die zet met `--set 1.1` eenmalig de startversie.
  Niet bij elke build of test en niet in GitHub Actions. Het script werkt zowel `Cargo.toml`
  als `Cargo.lock` bij; neem beide bestanden en het script in de samenvatting op.
- `--set 1.1` is alleen voor een bewuste migratie of correctie. Test de regels met
  `python assets/bump_version.py --self-test`; daarbij verandert er niets.
- De build leest de publieke versie uit Cargo en zet die in de exe en `latest.json`.
  GitHub Actions bouwt en publiceert bij elke push naar `master` automatisch deze versie.
  Lokaal blijft de release-build uit de volgende sectie verplicht; publiceren gebeurt niet
  zonder expliciete toestemming van de gebruiker.

## Bouw de .exe na elke taak opnieuw

Sluit elke taak waarbij de code is veranderd af met `cargo build --release`, zodat
`target/release/speechcontrol.exe` **altijd de nieuwste versie** is. Doe dit vóór de
Engelse samenvatting en vermeld het buildresultaat daarin.

- De build moet slagen (0 errors); vermeld eventuele warnings in de samenvatting.
- Lukt het linken niet (LNK1104 "cannot open file ... .exe/.pdb")? Dan houdt Proton Drive
  bestanden in `target/` vast (deze repo staat in een gesynchroniseerde map). Verwijder de
  verouderde bestanden en probeer opnieuw:
  `rm -f target/debug/build/speechcontrol/*/out/*.pdb target/debug/build/speechcontrol/*/out/*.exe`
- Draai ook `cargo test` als er tests zijn; vermeld het resultaat in de samenvatting.

## Commit en push na elke afgeronde taak

- Commit en push **elke afgeronde taak zelf**, ook pure documentatie-wijzigingen: rond de tests en
  de release-build af, voeg alle gewijzigde bestanden toe met `git add`, commit met `git commit`
  en push daarna met `git push origin master`. Wacht niet tot de gebruiker daar expliciet om vraagt.
- Gebruik de Engelse samenvatting uit de volgende sectie als **commit message** (titelregel plus
  bullets, precies zoals die in je antwoord staat).
- Een push naar `master` start automatisch de GitHub Actions-workflow die de release bouwt en
  publiceert; dat is de bedoeling. Publiceer verder niets buiten deze workflow om (geen handmatige
  releases of tags zonder overleg met de gebruiker).
- Commit alleen werk dat compleet en geverifieerd is (tests groen, build geslaagd). Ligt er nog een
  eerder afgeronde taak ongecommit in de working tree, commit die dan eerst als eigen commit met
  zijn eigen samenvatting voordat je aan de nieuwe taak begint.
- Twijfel je over de scope (bijvoorbeeld een destructieve actie of wijzigingen buiten de repo),
  vraag dat dan eerst aan de gebruiker in plaats van te committen en pushen.

## Verplichte Engelse commit-samenvatting na elke prompt

Rond je een prompt volledig af, eindig je je antwoord dan **altijd** met een samenvatting
**in het Engels** over wat je hebt gedaan. Dit geldt voor elke prompt, ook als je alleen
documentatie zoals deze AGENT.md of README.md hebt aangepast. De laatste tekst van je antwoord
moet direct als **commit message** te gebruiken zijn; geef dus niet alleen een Nederlandstalige
chatuitleg. Je gebruikt deze samenvatting zelf als commit message (zie de sectie
'Commit en push na elke afgeronde taak').

### Format van de samenvatting

1. **Eerste regel**: een korte titel in de gebiedende wijs (imperative mood), max. ~72 tekens,
   zonder punt aan het eind. Bijvoorbeeld: `Fix panic on "the 0 words" and simplify the settings UI`.
2. **Daarna**: een lege regel, gevolgd door bullets (met `-`) over:
   - wat er is veranderd en waarom (bugfixes, gedrag, performance, UI);
   - welke bestanden of modules zijn aangepast;
   - welke tests of builds zijn gedraaid en met welk resultaat
     (bijv. `cargo test`: 36 passed, 0 failed; `cargo build --release`: 0 warnings).
3. Vermeld **gedragsveranderingen expliciet**, zodat de gebruiker ze kan terugdraaien als dat nodig is.
4. Schrijf de samenvatting zo dat hij direct als commit message gebruikt kan worden:
   platte tekst met een titelregel en bullets, geen chat-opmaak die alleen in een gesprek werkt, geen emoji.

De samenvatting is tegelijk de commit message waarmee je de taak zelf commit en pusht
(zie 'Commit en push na elke afgeronde taak'); de gebruiker kan hem ook zelf hergebruiken.
