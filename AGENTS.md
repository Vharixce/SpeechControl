# AGENTS.md

Instructies voor coding agents die aan dit project werken (SpeechControl: Rust/egui Windows-app voor dicteren, voorlezen en spraakcommando's).

## Stop de agent altijd

- `stop task` en het exact ingestelde stopwoord (standaard `stop speech control`) moeten de
huidige agenttaak onmiddellijk stoppen en de wachtrij legen, niet als nieuwe taak in die
wachtrij komen. `stop speech control` stopt ook de actieve opname.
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
- Herken stopstukken ook in een gemengde zin. Delen vóór het stopwoord mogen in volgorde
  worden uitgevoerd, delen erna niet. Bij het ingestelde stopwoord gebruik je
  `Cmd::CancelSession(id)` zodat de opnamestaart niet alsnog wordt getranscribeerd;
  `stop task` stopt alleen de agent.
- Een stopphrase blijft altijd globaal geldig, ook als zijn transcriptie laat binnenkomt;
  negeer hem nooit op basis van de leeftijd van de opname. `CancelSession(id)` voorkomt wel
  dat een oude opname een nieuwere opname annuleert. `RefreshEpoch` ververst de actieve
  opname na de globale stop, zodat nieuwe dicteerstukjes weer als nieuwe actie gelden.
- Uitzondering: in **After recording** wordt spraak pas aan het einde getranscribeerd. Een
  spraakstop is daar dus pas na het beëindigen van de opname te herkennen. Live per pauze en
  het antwoordmicrofoon van de agent hebben deze beperking niet.
- De bestaande microfoondemping terwijl de AI zelf praat blijft bestaan (anders hoort hij
  zichzelf). Met een headset kan de gebruiker die demping uitzetten en toch tijdens spraak
  een stopzin zeggen. Verwijder de demping niet zonder een echo-oplossing.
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
- Gemengde agent- en chatstappen blijven afzonderlijk en in volgorde. `needs_agent_sequence` stuurt
  een agentstap met vervolgstappen naar één worker; binnen die worker rondt `talk::run_job` de
  agentstap synchroon af voordat directe invoer of Chat volgt. Bij een stop loopt alleen het directe
  prefix vóór de eerste agentstap nog; de agent en alle latere stappen worden geannuleerd.
- De classificatie krijgt maximaal vier recente chatberichten (1500 tekens) en het vorige spraakstuk
  (500 tekens, maximaal vijf minuten oud, ook over opname-sessies heen) als uitdrukkelijk historische,
  onbetrouwbare context. Houd de history-lock nooit tijdens HTTP vast. Een naar Chat verplaatste vraag
  krijgt het vorige spraakstuk als gelabelde context in het zichtbare bericht; `chat::current_query`
  sluit die context uit van de webquery. Always conversation hoeft dit niet, want al zijn beurten
  staan al in dezelfde geschiedenis.
- `say_chat_when_idle` wacht maximaal 8 seconden tot dicteren stopt voordat een antwoord wordt
  voorgelezen; blijft de opname actief, blijft het antwoord stil om echo-demping en audioverlies te
  voorkomen. `begin` controleert het question-slot vlak vóór `Recorder::start` opnieuw en houdt het
  daarna vast tot `recording=true`; de piep valt buiten het slot. Chat en agent-`ask` controleren na
  het claimen nog eens, zodat vraagmicrofoon en dicteermicrofoon niet tegelijk kunnen openen.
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
  spraak gebruiken de bestaande opname/transcriptie en Mistral Chat Completions met de volledige
  system/user/assistant-geschiedenis. Behoud de bestaande retry- en reasoning-modelafhandeling;
  een gewoon model krijgt temperatuur 0.7. Chat mocht roleplay doen, maar de systemprompt verbiedt
  doen alsof de AI een mens is en het claimen van pc-acties; die blijven in de aparte Agent.
- `src/chat.rs` bewaart maximaal 100 berichten. Bij `save_chat_history` staan ze in
  `%APPDATA\SpeechControl\chat.json`; anders worden nieuwe chatinhouden niet naar dat bestand of
  `log.txt` geschreven. Een bestaand bestand blijft tot **Clear chat** bestaan; die knop wist
  geheugen, bestand, tijdelijke bestanden en corrupt-backups. Neem een snapshot van de history en houd de mutex nooit tijdens webzoeken of
  HTTP vast. Begrens naast het aantal berichten ook de totale requestgrootte; verwijder oude beurten
  eerst en bewaar de nieuwste. Een corrupt bestand wordt waar mogelijk als `.corrupt` bewaard; als
  dat mislukt volgt een waarschuwing en wordt overschrijven geblokkeerd tot **Clear chat**.
- Optioneel webzoeken (`chat_web`, standaard uit) zoekt bij **elk** chatbericht via DuckDuckGo
  Instant Answer en daarna HTML-resultaten, niet via een veronderstelde Mistral
  Chat-Completions-websearch. Maak dat query-verkeer expliciet in de UI. Toon maximaal vijf bronnen
  met zichtbare URL's. Bij geen resultaten of een fout krijgt de gebruiker een duidelijke waarschuwing;
  verzin geen actuele informatie of bronnen.
- Spraakchat gebruikt één batchopname per bericht en maximaal 6 beurten inclusief het eerste
  bericht. Getypt chat volgt `chat_continuous`. Vraag en antwoord hebben een owner (`Agent` of
  `Chat`) en een unieke question-id; alleen de eigenaar en het exacte gerenderde question-id mogen
  het antwoord consumeren. Agent/chat delen één vraagslot zodat ze niet tegelijk een microfoon
  openen. Tijdens een chatvervolgvraag wordt getypte tekst via de owner-controlled answer-helper
  het antwoord, niet een tweede parallelle request. Ook ná transcriptie wint een intijd getypt
  antwoord of stop van de oudere audio. `stop`, `stop task` en de ingestelde stopzinnen moeten ook
  tijdens een request of vervolgbeurt meteen de chat stoppen; `stop_all` leegt beide wachtrijen en
  de monotone stop-epoch verhindert oude responses.
- Elke opname heeft een `CaptureKind`; dicteer-, agent- en chat-hotkeys mogen alleen hun eigen
  sessie afronden. Een globale stop annuleert een chatopname in plaats van zijn epoch te verversen.
  Read-aloud/start spraak wordt geweigerd tijdens een vraag en de antwoordrecorder gooit audio weg
  terwijl een stem actief is, zodat voorgelezen tekst nooit als toestemming wordt geïnterpreteerd.
  **Clear chat** is geblokkeerd zolang de chatworker draait of er berichten in de wachtrij staan.
- Test request-opbouw, history en webparsers zonder paid API-calls. Een live DuckDuckGo-test mag
  zonder Mistral-credits; een live Mistral-chat/roleplay-test niet stilletjes claimen als gedraaid.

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

## Verplichte Engelse commit-samenvatting na elke prompt

Rond je een prompt volledig af, eindig je je antwoord dan **altijd** met een samenvatting
**in het Engels** over wat je hebt gedaan. Dit geldt voor elke prompt, ook als je alleen
documentatie zoals deze AGENTS.md of README.md hebt aangepast. De laatste tekst van je antwoord
moet direct als **commit message** te kopiëren zijn; geef dus niet alleen een Nederlandstalige
chatuitleg. De gebruiker plakt deze samenvatting onbewerkt in Git.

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

Commit zelf niet, tenzij de gebruiker daar expliciet om vraagt; de samenvatting is bedoeld
voor de gebruiker om zelf te committen.
