# AGENTS.md

Instructies voor coding agents die aan dit project werken (SpeechControl: Rust/egui Windows-app voor dicteren, voorlezen en spraakcommando's).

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

## Verplichte afsluiting van elke taak

Zodra een prompt of taak volledig is afgerond, eindig je je antwoord **altijd** met een
samenvatting **in het Engels** over wat je hebt gedaan. De gebruiker gebruikt deze
samenvatting rechtstreeks als **commit message**.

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
