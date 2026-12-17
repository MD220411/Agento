# Agento – Plan

Stand: 2026-12-17

## 1. Ziel

Agento ist ein Harness für KI-Agenten, das wie ein Entwicklerteam arbeitet: Es plant, baut und wartet Software. Der Kern ist auf viele gleichzeitig laufende Agenten ausgelegt, nicht auf eine einzelne lange Session.

Zwei Qualitätsziele gelten gleichermaßen für die erzeugte Software und für Agento selbst:

- **Wartbar:** kleiner, verständlicher Code mit maschinell prüfbaren Kriterien.
- **Schlank und effizient:** so wenig Code, Abhängigkeiten und Laufzeitkosten wie für die Aufgabe nötig.

## 2. Festgelegte Entscheidungen

| Thema | Entscheidung |
|---|---|
| Sprache | Rust |
| Modelle | Lokale Modelle, zuerst Qwen 4 |
| Inferenzserver | Beliebig: jeder Server mit OpenAI-kompatibler HTTP-Schnittstelle (llama.cpp, Strata, vLLM, Ollama). Der Kern enthält keinen serverspezifischen Code; nur der automatische Start (Abschnitt 5.2) kennt llama.cpp |
| Serverstart | Agento startet llama.cpp selbst, wenn noch kein Modellserver läuft, und beendet ihn beim Schließen (Abschnitt 5.2) |
| Bedienung | `agento` öffnet eine Oberfläche im Terminal (Abschnitt 5.1), Unterbefehle bleiben für Skripte |
| Autonomie | Der Mensch gibt den Plan frei, danach arbeitet Agento selbstständig bis zum Ergebnis |
| Zielprojekte | Neue Projekte und bestehende Codebasen gleichwertig |
| Sprachen der Zielprojekte | Der Kern ist sprachunabhängig. Sprachspezifisch sind nur die Befehle in der Konfiguration und die Erkennung in `agento init` |
| Sandbox | Shell-Befehle laufen in Containern. Standard ist Podman (ohne Daemon, ohne Root-Rechte, ohne Lizenzkosten), Docker wird über dieselbe Befehlsschnittstelle unterstützt. Agento nimmt, was installiert ist |
| Modellzuteilung | Agento erkennt die Modelle aller verbundenen Endpunkte selbst, misst Geschwindigkeit und Qualität und teilt jedem Modell die passenden Rollen zu (Abschnitt 4.10) |
| Plattformen | Windows und Linux aus einer gemeinsamen Codebasis, beide als fertige Programme veröffentlicht (Abschnitt 6.1) |
| Repository | GitHub, Konto MD220411, ein öffentliches Repository für beide Plattformen |
| Testumgebung | Ein eigener Linux-Rechner mit fertig eingestelltem llama.cpp und Qwen 4 in 4-Bit-Quantisierung. Dort wird jede Version getestet. Die Einstellung des Servers ist nicht Aufgabe von Agento: Es übernimmt den Startbefehl unverändert |
| Auslieferung | Ab der ersten Version steht die Linux-Version als Download auf GitHub bereit und aktualisiert sich mit `agento update` (Abschnitt 6.1) |
| Tool-Ausführung | Eigene Ausführungsschicht mit Warteschlangen, damit kein Agent unnötig wartet (Abschnitt 4.4) |

## 3. Was lokale Modelle für das Design bedeuten

Lokale Modelle sind der wichtigste Einflussfaktor auf die Architektur.

- **Parallelität ist eine Server-Eigenschaft.** Der Inferenzserver bestimmt, wie viele Anfragen gleichzeitig laufen (Slots bei llama.cpp, Batching bei vLLM). Der Scheduler bekommt pro Endpunkt eine feste Obergrenze und darf sie nie überschreiten.
- **Kontextfenster sind klein und teuer.** Mehr parallele Slots bedeuten meist weniger Kontext pro Slot. Jede Aufgabe muss deshalb mit einem kurzen, gezielt zusammengestellten Kontext auskommen.
- **Tool-Aufrufe sind unzuverlässiger.** Agento braucht einen toleranten Parser, eine einfache Edit-Syntax (Suchen/Ersetzen statt Diff-Format) und eine Wiederholung mit Fehlermeldung, wenn ein Aufruf ungültig ist.
- **Schwächere Modelle brauchen kleinere Aufgaben.** Der Planer zerlegt so fein, dass eine Aufgabe wenige Dateien betrifft. Die Verifikation fängt ab, was das Modell falsch macht.
- **Prefix-Caching nutzen.** System-Prompt und Tool-Beschreibungen bleiben pro Rolle bytegleich und stehen am Anfang, damit der Server seinen Cache wiederverwenden kann.
- **Mehrere Endpunkte.** Mehrere Server mit unterschiedlichen Modellen auf verschiedenen GPUs oder Rechnern arbeiten als ein gemeinsamer Verbund. Welches Modell welche Rolle übernimmt, ermittelt Agento selbst (Abschnitt 4.10).
- **VRAM ist die knappe Ressource.** Auf einer einzelnen GPU teilen sich alle Slots den Speicher für ihren Kontext. Mehr Slots bedeuten also weniger Kontext je Slot oder ein kleineres Modell. Das sinnvolle Verhältnis wird gemessen.
- **Serverunterschiede liegen in der Konfiguration.** Server unterscheiden sich darin, ob sie Tool-Aufrufe strukturiert zurückgeben oder als Text im Antwortinhalt. Pro Endpunkt gilt deshalb ein Tool-Modus, den `agento probe` ermittelt: `native` (Server liefert `tool_calls`) oder `text` (Agento parst die Aufrufe selbst aus der Antwort). Der Textmodus funktioniert mit jedem Server. Standard ist `native`: Im Test mit Qwen 4 (2026-12-17) löste er dieselben Aufgaben zwei- bis dreimal schneller.
- **Qwen 4 als Referenzmodell.** Prompts, Tool-Format und Aufgabengröße werden in Phase 1 auf dem Testrechner an Qwen 4 erprobt und eingestellt. Ergebnis der ersten Messung: Qwen 4 ist auf `<function=…><parameter=…>` trainiert. JSON-Vorgaben vermischt es mit diesem Format, deshalb nutzt auch der Textmodus dieses Format.

## 4. Architektur

Der Kern ist ein Scheduler über einem persistenten Aufgabengraphen. Ein Agent ist ein kurzlebiger Worker, der genau eine Aufgabe abarbeitet und danach endet.

```
Ziel ──> Planer ──> Aufgabengraph ──> [Freigabe durch den Menschen]
                         │
                     Scheduler ──────────────┐
                         │                   │ begrenzt durch Slots je Endpunkt
          ┌──────────────┼──────────────┐    │
      Worker A       Worker B       Worker C      (je eigene Arbeitskopie)
          │              │              │
          └────────> Verifikation <─────┘         (Checks + Reviewer)
                         │
                    Merge-Queue ──> Hauptbranch
```

### 4.1 Aufgabengraph

Der gesamte Zustand liegt auf der Platte, je Projekt in einem Ordner außerhalb davon (`~/.local/share/agento`, unter Windows `%LOCALAPPDATA%\agento`). Kein Zustand lebt nur im Kontext eines Modells, deshalb ist jeder Lauf unterbrechbar und fortsetzbar.

Es sind JSON-Dateien, die am Stück ersetzt werden, keine Datenbank: Ein Gespräch wird immer ganz gelesen und geschrieben, und SQLite wäre die größte Abhängigkeit des Programms. Das gilt, bis der Aufgabengraph Abfragen braucht, die sich so nicht beantworten lassen.

Eine Aufgabe enthält:

| Feld | Bedeutung |
|---|---|
| `id`, `parent` | Identität und Herkunft (Ziel → Teilaufgaben) |
| `role` | Planer, Implementierer, Reviewer oder Maintainer |
| `description` | Was zu tun ist |
| `acceptance` | Prüfbare Kriterien, möglichst als Befehl |
| `deps` | Aufgaben, die vorher fertig sein müssen |
| `files` | Voraussichtlich betroffene Dateien, zur Konfliktvermeidung |
| `status` | geplant, freigegeben, bereit, läuft, in Prüfung, fertig, gescheitert |
| `attempts`, `result` | Versuche und Kurzbericht des Workers |

### 4.2 Scheduler

- Startet jede Aufgabe, deren Abhängigkeiten erfüllt sind, bis zur konfigurierten Höchstzahl an Workern.
- Ein Modell-Slot gehört einer einzelnen Anfrage, nicht einem Worker. Während ein Worker auf ein Tool wartet, nutzt ein anderer den Slot. Deshalb laufen mehr Worker als Slots, und die teuerste Ressource (das Modell) steht nie still, solange Arbeit da ist.
- Startet zwei Aufgaben mit überlappenden `files` nicht gleichzeitig.
- Begrenzt Versuche pro Aufgabe. Nach dem letzten Fehlversuch geht die Aufgabe mit dem Fehlerbericht an den Planer zurück oder wird dem Menschen gemeldet.

### 4.3 Worker und Tools

Ein Worker ist ein Loop: Kontext zusammenstellen, Modell anfragen, Tool ausführen, wiederholen bis zum Abschluss oder Limit.

Der Tool-Satz bleibt bewusst minimal, weil jede Tool-Beschreibung in jeder Anfrage Kontext kostet:

- `read` – Datei oder Ausschnitt lesen
- `write` – Datei anlegen oder ganz ersetzen. Eigenes Tool, weil ein leerer Suchtext im Tool-Format von Qwen 4 beim Parsen verloren geht
- `edit` – Suchen/Ersetzen in einer bestehenden Datei
- `search` – Inhalts- und Dateinamensuche
- `shell` – Befehl in der Arbeitskopie ausführen, mit Zeitlimit und gekürzter Ausgabe
- `done` – Aufgabe mit Kurzbericht abschließen

Tool-Ausgaben werden hart gekürzt, bevor sie in den Kontext gehen.

### 4.4 Tool-Ausführung

Alle Tool-Aufrufe laufen über eine gemeinsame Ausführungsschicht. Ihr Ziel: Kein Agent wartet länger als nötig, und keine Arbeit wird doppelt gemacht.

**Warteschlangen nach Ressourcenklasse**

| Klasse | Tools | Regel |
|---|---|---|
| Leicht | `read`, `search`, `write`, `edit` | Laufen sofort im Agento-Prozess, ohne Warteschlange und ohne Container |
| Schwer | `shell` (Build, Tests, Checks) | Warteschlange mit Obergrenze, abgeleitet aus CPU-Kernen und Arbeitsspeicher, damit sich parallele Builds nicht gegenseitig ausbremsen |

In der schweren Warteschlange gilt eine Reihenfolge: Checks der Merge-Queue zuerst (sie blockieren alle nachfolgenden Merges), danach kurze vor langen Befehlen, gemessen an der bisherigen Laufzeit desselben Befehls.

**Nicht warten müssen**

- Gibt das Modell in einer Antwort mehrere Tool-Aufrufe aus, laufen voneinander unabhängige Aufrufe gleichzeitig (etwa mehrere `read`). Schreibende Aufrufe laufen in der angegebenen Reihenfolge.
- Wartet ein Worker auf einen schweren Befehl, ist sein Modell-Slot frei für andere (Abschnitt 4.2).
- Jeder Befehl hat ein Zeitlimit. Bei Überschreitung wird er abgebrochen, und der Worker erhält die bis dahin entstandene Ausgabe.

**Keine doppelte Arbeit**

- **Ergebnis-Cache für Checks:** Schlüssel ist der Git-Tree-Hash plus der Befehl. Wurde derselbe Check auf demselben Stand schon ausgeführt, kommt das Ergebnis aus dem Cache. Das spart vor allem in der Merge-Queue und bei Wiederholungsversuchen.
- **Geteilter Build-Cache:** Arbeitskopien teilen sich einen Compiler-Cache, damit nicht jeder Worker das Projekt von null baut. Die Umsetzung hängt von der Sprache ab und wird in der Konfiguration als Cache-Verzeichnis angegeben.
- **Gezielte Checks:** Während der Arbeit führt ein Worker nur die Tests der betroffenen Teile aus, sofern das Projekt einen Befehl dafür konfiguriert. Die vollständigen Checks laufen einmal in der Merge-Queue.

**Effiziente Tools**

- `read` und `search` laufen ohne Prozessstart. `search` nutzt die Bibliotheken hinter ripgrep, beachtet `.gitignore` und durchsucht Dateien parallel.
- `read` liefert Zeilenbereiche statt ganzer Dateien, `search` liefert Treffer mit begrenzter Anzahl. Beides spart Kontext und damit Modellzeit.
- `shell` gibt bei langen Ausgaben Anfang und Ende zurück, bei fehlgeschlagenen Checks bevorzugt die Fehlerzeilen.

**Messung:** Agento protokolliert pro Tool-Aufruf Wartezeit und Laufzeit sowie pro Worker den Anteil der Zeit, in der er auf Modell, Tool oder Warteschlange wartet. `agento status` zeigt diese Werte, damit Engpässe sichtbar sind, bevor optimiert wird.

### 4.5 Isolation und Integration

- Jeder schreibende Worker erhält eine eigene Arbeitskopie. Das Projekt ändert sich erst, wenn seine Aufgabe fertig ist.
- Die Kopien verwaltet ein eigenes Git-Repository neben ihnen, nicht das des Projekts. Damit bleibt dessen `.git` unberührt, nicht committete Änderungen des Menschen sind in der Kopie enthalten, und es geht auch ohne Git im Projekt. Echte Worktrees begännen beim letzten Commit.
- Übernommen wird je Datei mit einem Dreiwege-Vergleich gegen den Stand bei Beginn der Aufgabe. Bei einem Konflikt ändert sich im Projekt nichts; die Kopie enthält dann beide Fassungen, und der Agent führt sie auf Wunsch zusammen. `/undo` ist derselbe Vergleich in Gegenrichtung.
- Läuft kein Container, arbeitet der Agent direkt im Projekt, weil Befehle außerhalb eines Containers ohnehin alles erreichen. Dasselbe gilt für Projekte mit weiteren Repositorys und für sehr große.
- Jeder Worker erhält einen eigenen Container, der für die Dauer der Aufgabe lebt. Shell-Befehle werden in den laufenden Container hineingereicht, statt pro Befehl einen neuen zu starten.
- Im Container sind nur die Arbeitskopie (unter `/work`) und ein Volume je Projekt für Caches, Pakete und Bauergebnisse eingebunden. Der Rest ist schreibgeschützt, der Container hat keine besonderen Rechte. Netzwerkzugriff ist standardmäßig aus; nur der Mensch schaltet ihn frei.
- Agento ruft das Programm der Container-Laufzeit auf (Podman oder Docker, konfigurierbar) und bindet keine Container-Bibliothek ein. Das Image wählt Agento nach dem Projekt, oder das Projekt legt es in der Konfiguration fest.
- Der Container startet im Hintergrund, bevor der erste Befehl kommt. Gemessen unter Windows: 0,4 s für den Start, 0,35 s zusätzlich je Befehl. Ein Vorrat an Containern ist deshalb nicht nötig.
- Der Container hängt an der Eingabe, die Agento ihm offen hält. Endet Agento, auch durch einen Absturz, endet der Container von selbst.
- **Was ein Container allein nicht abdeckt:** Dateien, die außerhalb wirken. `.git` ist nur lesbar, im Container und für `write` und `edit`, weil Git dort eingetragene Programme später mit den Rechten des Benutzers startet. Die Werkzeuge im Agento-Prozess folgen keinen Links aus dem Projekt hinaus. Ein Projekt darf in seiner `agento.toml` nur das Image wählen, nicht den Schutz lockern.
- Ist eine Laufzeit installiert, aber nicht benutzbar, laufen keine Befehle. Ohne jede Laufzeit laufen sie direkt, und die Statuszeile zeigt dauerhaft „ohne Container“.
- Agento ruft das `git`-Programm auf, statt eine Git-Bibliothek einzubinden.
- Die Merge-Queue integriert Ergebnisse einzeln: auf den neuen Stand bringen, Checks ausführen, übernehmen. Bei einem Konflikt entsteht eine neue Aufgabe zur Auflösung.

### 4.6 Rollen

| Rolle | Aufgabe | Darf schreiben |
|---|---|---|
| Planer | Zerlegt ein Ziel in Aufgaben mit Akzeptanzkriterien | Nein |
| Implementierer | Setzt genau eine Aufgabe um | Ja, in der eigenen Arbeitskopie |
| Reviewer | Prüft den Diff gegen Aufgabe und Budgets, ohne die Begründung des Implementierers zu kennen | Nein |
| Maintainer | Sucht ohne Auftrag nach totem Code, Duplikaten, unnötigen Abhängigkeiten und Vereinfachungen und erzeugt daraus Aufgaben | Nein, erzeugt nur Aufgaben |

Jede Rolle hat einen eigenen System-Prompt, einen eigenen Tool-Satz und einen zugewiesenen Endpunkt.

### 4.7 Verifikation

„Fertig" ist nie die Selbstauskunft eines Agenten. Eine Aufgabe gilt als fertig, wenn:

1. die im Projekt konfigurierten Checks grün sind (Build, Tests, Linter, Formatierung),
2. die Akzeptanzkriterien der Aufgabe erfüllt sind,
3. der Reviewer zustimmt,
4. kein Budget ohne akzeptierte Begründung verschlechtert wurde.

### 4.8 Budgets für Schlankheit

Bei jedem Merge erfasst Agento Kennzahlen des Zielprojekts und speichert sie im Verlauf:

- Codezeilen (ohne Tests)
- Anzahl direkter und transitiver Abhängigkeiten
- Größe des Build-Ergebnisses
- optional: Laufzeit eines konfigurierten Benchmarks

Ein Diff, der eine Kennzahl verschlechtert, braucht eine Begründung, die der Reviewer bewertet. Der Maintainer hat das ausdrückliche Ziel, die Kennzahlen bei gleichem Verhalten zu senken.

### 4.9 Arbeiten in bestehenden Codebasen

- **Projektprofil:** Beim ersten Start (`agento init`) erkennt Agento Sprache, Build- und Testbefehle und schreibt sie in die Konfiguration. Der Mensch korrigiert sie bei Bedarf.
- **Repo-Karte:** Eine kompakte Übersicht aus Verzeichnisbaum und den wichtigsten Symbolen je Datei, die dem Planer als Einstieg dient. Erste Version auf Basis einfacher Mustersuche, ein Parser kommt erst bei nachgewiesenem Bedarf.
- **Erkundungsaufgaben:** Der Planer kann lesende Aufgaben erzeugen, deren Ergebnis ein kurzer Bericht ist, der in den Kontext späterer Aufgaben einfließt.
- **Konventionen:** Eine Datei `AGENTO.md` im Zielprojekt enthält Regeln, die jeder Worker in den Kontext bekommt.

Bei neuen Projekten entfällt die Erkundung, stattdessen legt die erste Aufgabe Gerüst und Checks an.

### 4.10 Modellerkennung und Zuteilung

Der Mensch trägt nur die Adressen der Endpunkte ein. Alles Weitere ermittelt `agento probe` und speichert es im Store.

**Erkennung**

- Agento fragt jeden Endpunkt nach seinen Modellen (`/v1/models`).
- Die Kontextgröße wird übernommen, wenn der Server sie meldet. Sonst wird sie in der Konfiguration angegeben.
- Der Tool-Modus wird ausprobiert: Liefert der Server strukturierte Tool-Aufrufe zuverlässig, gilt `native`, sonst `text`.

**Geschwindigkeit**

- Gemessen werden die Zeit bis zum ersten Token und die Tokens pro Sekunde.
- Ein Lasttest mit 1, 2, 4, 8 … gleichzeitigen Anfragen ermittelt die Slot-Zahl: Sie liegt dort, wo der Gesamtdurchsatz nicht mehr steigt.

**Qualität**

Eine kleine, feste Aufgabensammlung je Rolle, die maschinell ausgewertet wird:

| Rolle | Probeaufgabe | Auswertung |
|---|---|---|
| Alle | Tool-Aufrufe nach Vorgabe erzeugen | Anteil gültiger Aufrufe |
| Implementierer | Kleine Änderungen in einem Beispielrepo | Tests grün, Anzahl der Schritte |
| Planer | Ein Ziel in Aufgaben zerlegen | Gültiger Graph, Aufgaben einzeln lösbar |
| Reviewer | Diffs mit eingebauten Fehlern prüfen | Gefundene Fehler, falsche Beanstandungen |

Die Sammlung bleibt klein, damit eine Messung Minuten dauert und nicht Stunden.

**Zuteilung**

- Jede Rolle hat eine Mindestqualität. Unter den Modellen, die sie erreichen, bekommt die Anfrage dasjenige mit freiem Slot und dem höchsten Durchsatz.
- Ist das beste Modell belegt, weicht der Scheduler auf das nächste geeignete aus, statt zu warten.
- Erreicht kein Modell die Mindestqualität einer Rolle, meldet Agento das, statt mit einem ungeeigneten Modell zu arbeiten.
- Der Mensch kann die Zuteilung in der Konfiguration überschreiben.

**Laufende Anpassung**

Die Messwerte aus dem echten Betrieb fließen zurück: Erfolgsquote im ersten Versuch, Ablehnungen durch den Reviewer, ungültige Tool-Aufrufe, tatsächlicher Durchsatz. Fällt ein Endpunkt aus oder kommt einer hinzu, passt sich die Zuteilung ohne Neustart an.

## 5. Bedienung

```
agento                      Oberfläche im Terminal öffnen
agento init                 Projekt erkennen, Konfiguration anlegen
agento probe                Endpunkte erkennen, Modelle messen, Rollen zuteilen
agento task "<Aufgabe>"      Ein einzelner Agent bearbeitet eine Aufgabe, ohne Plan (ab Phase 1)
agento plan "<Ziel>"        Planer erzeugt Aufgaben, Ausgabe als lesbarer Plan
agento approve              Plan freigeben (oder: agento plan --edit zum Ändern)
agento run                  Scheduler starten, läuft bis fertig oder blockiert
agento status               Aufgaben, laufende Worker, Kennzahlen
agento log <task>           Verlauf eines Workers
agento maintain             Maintainer-Durchlauf, erzeugt einen Plan zur Freigabe
agento update               Auf die neueste Version von GitHub aktualisieren
```

Der Freigabeschritt gilt für jeden Plan, auch für die Vorschläge des Maintainers. Später lässt er sich pro Rolle abschaltbar machen, um den Autonomiegrad zu erhöhen.

### 5.1 Oberfläche im Terminal

`agento` ohne Unterbefehl öffnet die Oberfläche. Grundsatz: alles Wichtige ist da, aber nur das gerade Nötige ist sichtbar.

```
 Verlauf   Änderungen 2   Aufgaben 2   Hilfe                 projekt   main
────────────────────────────────────────────────────────────────────────────
 ▌ Füge dem CLI Prioritäten hinzu

   Prioritäten ergänzt, 7 Tests sind grün.

   todo/cli.py   +12  −3
   test_todo.py  +27
   ✓ Fertig  7 Schritte · 31 s

 ▌ Und jetzt eine Sortierung danach

   lesen      todo/cli.py, test_todo.py
   ändern     todo/cli.py  +4  −1
   ausführen  python -m unittest  2,1 s
   ●○○ denkt  Schritt 4 · 12 s

   wartet  Aktualisiere die README
────────────────────────────────────────────────────────────────────────────
 › Eingabe
────────────────────────────────────────────────────────────────────────────
 ● arbeitet  qwen4  Kontext 28 %    Tab Ansicht  Strg+O Details  Esc abbrechen
```

**Vier Ansichten**, Wechsel mit Tab: Verlauf (Gespräch und Werkzeuge), Änderungen (Git-Diff des Projekts, vorweg eine Dateiliste), Aufgaben (laufend, wartend, erledigt), Hilfe.

**Übersicht im Verlauf**

- Eine fertige Aufgabe zeigt nur Frage, Antwort, geänderte Dateien und eine Abschlusszeile. Abgebrochene und gescheiterte Aufgaben bleiben aufgeklappt, damit die Ursache sichtbar ist.
- Während der Arbeit steht je Schritt eine Zeile. Aufeinanderfolgende Lesezugriffe und Änderungen derselben Datei werden zusammengefasst.
- Diffs stehen in der Ansicht „Änderungen“. Strg+O zeigt sie auch im Verlauf, zusammen mit Ausgaben und Gedanken des Modells.
- Was gerade geschieht, steht direkt unter dem letzten Schritt. Die Zeile ganz unten enthält nur Zustand, Modell, Kontext und höchstens drei zur Lage passende Tasten.
- Wartende Aufgaben stehen direkt über der Eingabe.
- Text wird höchstens 110 Zeichen breit gesetzt, damit er in großen Fenstern lesbar bleibt.

**Farben:** Jede Farbe hat genau eine Bedeutung. Es gibt kein Grau und keine Graustufen, nur reine Farben auf Schwarz. Sie stammen aus dem festen Teil der 256-Farben-Palette und sehen deshalb in jedem Terminal und über SSH gleich aus.

| Farbe | Bedeutung |
|---|---|
| Weiß | Text |
| Cyan | Bedienung: aktive Ansicht, Tasten, Auswahl, Code im Text |
| Magenta | Eingaben des Menschen |
| Blau | Lesen und Suchen, Linien |
| Orange | Dateien schreiben und ändern |
| Gelb | Befehle und alles, was gerade läuft |
| Grün | Erfolg, hinzugefügte Zeilen |
| Rot | Fehler, entfernte Zeilen |

**Verhalten**

- Die Antwort des Modells erscheint live, auch das Schreiben langer Dateien ist als Fortschritt sichtbar.
- Esc bricht sofort ab, einschließlich laufender Befehle. Das Gespräch bleibt erhalten und lässt sich fortsetzen.
- Eingaben während der Arbeit kommen in eine Warteschlange. Nach Abbruch oder Fehler hält sie an, bis der Mensch weitermacht; eine Korrektur kommt dann vor den wartenden Aufgaben dran.
- Folgeaufgaben kennen das bisherige Gespräch, `/new` beginnt ein neues.
- `/undo` nimmt die letzte Aufgabe zurück. Hat der Mensch seitdem dieselben Stellen verändert, bleibt alles, wie es ist.
- Nach Abbruch oder Fehler bleiben die Änderungen in der Arbeitskopie: „weiter“ setzt sie fort, `/apply` übernimmt sie, `/undo` verwirft sie.
- War beim Beenden etwas unfertig, geht es beim nächsten Start dort weiter. Sonst beginnt ein neues Gespräch, `/resume` holt das letzte zurück.
- Ist der Modellserver nicht erreichbar, versucht Agento es von selbst weiter.
- Strg+O schaltet zwischen knapper Darstellung und allen Details um (Ausgaben, Gedanken des Modells).

**Ausblick Phase 2:** Laufen mehrere Agenten, zeigt die Ansicht „Aufgaben" eine Zeile je Agent, und der Verlauf gilt für den ausgewählten.

**Technik:** `crossterm` für Tastatur und Terminal, dazu ein eigener Zeichner, der nur geänderte Zeilen ausgibt. Ein UI-Framework wie ratatui brächte rund 30 weitere Pakete für eine Oberfläche, die nur aus farbigen Zeilen besteht. Der Agent meldet seine Arbeit als Ereignisse, die Oberfläche und `agento task` stellen sie nur dar.

### 5.2 Automatischer Start von llama.cpp

Ziel: `agento` eintippen und loslegen. Beim Öffnen geht Agento in dieser Reihenfolge vor:

1. **Ein Server läuft schon:** Agento benutzt ihn. Ohne eingestellte Adresse sucht es auf den Standardports von llama.cpp, 8080 und 9931 (je nach Version).
2. **Ein Startbefehl ist bekannt:** Agento führt ihn aus, zeigt die Ladezeit und verbindet sich, sobald das Modell bereit ist. Eingaben sind sofort möglich und warten so lange.
3. **Nichts ist bekannt:** Agento sucht `llama-server` und GGUF-Modelle an den üblichen Orten. Bei einem einzigen Modell startet es sofort, bei mehreren wählt der Mensch.

**Eigene Einstellungen bleiben erhalten.** Läuft ein von Hand gestarteter llama.cpp-Server, liest Agento dessen Programm, Parameter, Arbeitsverzeichnis und llama.cpp-Umgebungsvariablen aus und merkt sie sich als Startbefehl. Beim nächsten Mal startet es ihn genauso. Ein gemerkter Befehl wird nie überschrieben.

**Regeln**

- Startbefehle stehen nur in der Konfiguration des Benutzers (`~/.config/agento/agento.toml`, unter Windows `%APPDATA%\agento\agento.toml`). In der `agento.toml` eines Projekts sind sie ein Fehler, weil sonst ein fremdes Repository beim Öffnen Programme starten könnte.
- Der Befehl ist eine Liste aus Programm und Parametern und läuft ohne Shell. Damit gibt es keine Fragen zu Anführungszeichen.
- Agento beendet beim Schließen nur den Server, den es selbst gestartet hat, auch wenn das Terminalfenster geschlossen wird.
- Endet der Server beim Start, zeigt Agento die letzten Fehlerzeilen und versucht es nicht endlos weiter. Das ganze Protokoll steht in `server.log` neben der Konfiguration.
- Ein selbst gefundenes Modell startet mit 32.768 Tokens Kontext und einem Slot; die Verteilung auf GPU und Arbeitsspeicher übernimmt llama.cpp.

Konfiguration in `agento.toml` (Auszug):

```toml
# Nur die Adresse ist Pflicht. Modell, Slots, Kontext und Tool-Modus
# ermittelt `agento probe`; jeder Wert lässt sich hier überschreiben.
[[endpoint]]
url = "http://localhost:8080/v1"

[[endpoint]]
url = "http://192.168.0.20:8080/v1"
slots = 8               # Beispiel für eine Überschreibung
# Nur in der Konfiguration des Benutzers:
# start = ["llama-server", "-m", "/models/qwen4.gguf", "--port", "8080"]

[sandbox]               # optional
image = "docker.io/library/rust:1"
# Nur in der Konfiguration des Benutzers:
# runtime = "podman"    # "docker" oder "none"
# network = true

[exec]
workers = 12            # mehr als die Summe der Slots
heavy = 4               # gleichzeitige schwere Befehle

[roles]                 # optional, sonst automatische Zuteilung
# planner = "<Modellname>"

[checks]
build = "cargo build"
test = "cargo test"
test_scoped = "cargo test -p {package}"
lint = "cargo clippy -- -D warnings"

[limits]
attempts = 3
steps_per_task = 40
```

## 6. Technische Umsetzung

Ein einzelnes Crate mit Modulen. Ein Workspace kommt erst, wenn es einen konkreten Grund gibt.

```
src/
  main.rs        CLI
  config.rs      agento.toml
  server.rs      llama.cpp finden, starten und beenden
  model.rs       OpenAI-kompatibler Client, Slot-Begrenzung, Tool-Call-Parser
  probe.rs       Modellerkennung, Messung, Zuteilung der Rollen
  tools.rs       read, write, edit, search, shell, done
  tree.rs        Befehl samt allen Nachfahren beenden
  exec.rs        Tool-Ausführung: Warteschlangen, Ergebnis-Cache, Zeitmessung
  sandbox.rs     Container starten, Befehle hineinreichen, beenden
  worker.rs      Agenten-Loop
  roles.rs       Prompts und Tool-Sätze je Rolle
  scheduler.rs   Auswahl und Start bereiter Aufgaben
  workspace.rs   Arbeitskopie, Übernehmen, Zurücknehmen; später Merge-Queue
  verify.rs      Checks, Budgets
  update.rs      Selbstaktualisierung über GitHub-Releases
  ui.rs          Oberfläche: Zustand, Tasten, Befehle
  ui/            screen.rs (Farben, Zeichner), view.rs (Darstellung), input.rs (Eingabezeile), saved.rs (gespeichertes Gespräch)
```

Abhängigkeiten, jede muss ihren Platz rechtfertigen:

| Crate | Zweck |
|---|---|
| `tokio` | Nebenläufigkeit, Prozesse |
| `reqwest` | HTTP zum Inferenzserver |
| `serde`, `serde_json`, `toml` | Datenformate |
| `toml_edit` | Startbefehl in die Konfiguration eintragen, ohne Kommentare zu verlieren; steckt ohnehin in `toml` |
| `clap` | CLI |
| `windows-sys` | nur Windows: Job-Objekt zum Beenden von Befehlen, kommt mit tokio ohnehin mit |
| `crossterm`, `unicode-width` | Oberfläche: Tastatur, Terminal, Zeichenbreiten |
| `ignore`, `regex` | Suche im Prozess (Verzeichnislauf und Regex-Bibliothek aus ripgrep) |
| `sha2` | Prüfsumme bei der Selbstaktualisierung |

### 6.1 Plattformen und Repository

- **Eine Codebasis für Windows und Linux.** Plattformspezifischer Code ist auf Prozessstart, Pfade und Container-Aufruf begrenzt und liegt in `sandbox.rs`, `tools.rs` und `tree.rs`.
- **Container sind immer Linux-Container.** Unter Linux laufen sie direkt, unter Windows über WSL2 (Podman-Maschine oder Docker Desktop). Die Zielprojekte werden damit auf beiden Plattformen in derselben Umgebung gebaut und getestet.
- **Ein Repository** auf GitHub unter dem Konto MD220411. Zwei getrennte Repositories würden jede Änderung verdoppeln.
- **Automatische Prüfung:** GitHub Actions baut und testet jede Änderung auf Windows und Linux.
- **Veröffentlichung:** Ein Versions-Tag (`v0.1.0`, `v0.1.1`, …) löst den Bau aus. Dabei entstehen zwei fertige Programme, `x86_64-pc-windows-msvc` und `x86_64-unknown-linux-musl`, als Download in den GitHub-Releases. Das gilt ab der ersten Version.
- **Linux-Programm ohne Systemabhängigkeiten:** Die Linux-Version wird statisch gebaut (musl), damit sie auf jedem Linux-Rechner ohne weitere Installation läuft.
- **Aktualisierung:** `agento update` fragt GitHub nach der neuesten Version, lädt das passende Programm, prüft die Prüfsumme und ersetzt sich selbst. `agento update --check` zeigt nur an, ob es eine neue Version gibt.
- **Erstinstallation:** ein `curl`-Befehl (siehe README) oder ein Download über die Release-Seite. Weil das Repository öffentlich ist, brauchen Download und Aktualisierung kein GitHub-Token.

Regeln für den Bau von Agento selbst:

- Kein Plugin-System, keine Abstraktion ohne zweiten Anwendungsfall.
- Eine neue Abhängigkeit nur, wenn die Eigenlösung deutlich mehr Code wäre.
- Die eigenen Budgets (Codezeilen, Abhängigkeiten, Binärgröße) gelten ab Phase 4 auch für Agento.

## 7. Bauphasen

| Phase | Inhalt | Abnahmekriterium |
|---|---|---|
| 1 | Modell-Client mit beiden Tool-Modi, Tools, Worker-Loop, minimale CLI, automatische Prüfung auf Windows und Linux, Veröffentlichung über GitHub-Releases, `agento update` | Die Linux-Version wird von GitHub auf den Testrechner geladen, löst dort mit llama.cpp und Qwen 4 eine kleine Aufgabe in einem Testrepo und aktualisiert sich auf eine Folgeversion |
| 2 | Gespeicherter Zustand, Aufgabengraph, Scheduler, Arbeitskopien, Container, Tool-Ausführung mit Warteschlangen und Zeitmessung, `agento probe` für Erkennung und Geschwindigkeit, mehrere Endpunkte | Mehrere unabhängige Aufgaben laufen parallel und landen konfliktfrei im Hauptbranch; die Modell-Slots sind dabei durchgehend ausgelastet |
| 3 | Planer, Freigabe, Reviewer, Verifikation, Merge-Queue, Qualitätsmessung und automatische Rollenzuteilung | Ein Ziel wird geplant, freigegeben, umgesetzt, geprüft und integriert |
| 4 | Projektprofil, Repo-Karte, Budgets, Maintainer | Agento arbeitet in einem fremden Repo und schlägt nachweisbare Vereinfachungen vor |
| 5 | Self-Hosting, einstellbarer Autonomiegrad | Agento setzt eine eigene Erweiterung an sich selbst um |

## 8. Risiken

| Risiko | Gegenmaßnahme |
|---|---|
| Lokale Modelle scheitern an Tool-Aufrufen | Einfache Edit-Syntax, toleranter Parser, Wiederholung mit Fehlermeldung; in Phase 1 mit mehreren Modellen testen |
| Planer zerlegt schlecht, Aufgaben sind zu groß | Freigabe durch den Menschen, Rückgabe gescheiterter Aufgaben an den Planer, Obergrenze für betroffene Dateien |
| Parallele Änderungen erzeugen Merge-Konflikte | Dateiüberlappung im Scheduler vermeiden, Merge-Queue, Konfliktaufgaben |
| Agenten laufen endlos | Schrittlimit, Versuchslimit, Zeitlimit je Shell-Befehl |
| Shell-Befehle richten Schaden an | Container je Worker, nur Arbeitskopie und Cache eingebunden, Netzwerk standardmäßig aus, `.git` nur lesbar |
| Container bremsen unter Windows (eingebundene Windows-Pfade sind in WSL2-Containern langsam) | Gemessen: Viele kleine Dateien im Projekt sind langsam (eine Python-Umgebung anlegen dauert 18 s). Caches und Bauergebnisse liegen deshalb in einem Volume im Linux-Dateisystem; Arbeitskopien folgen dorthin, falls nötig |
| Geteilter Build-Cache führt zu Sperren oder falschen Ergebnissen | Nur Caches verwenden, die für parallelen Zugriff gebaut sind; pro Sprache in Phase 2 prüfen |
| Parallele Builds überlasten die Maschine, die auch das Modell ausführt | Obergrenze für schwere Befehle, Messung der Wartezeiten |
| Agento selbst wird zu groß | Eigene Budgets, Maintainer läuft auf dem eigenen Repo |

## 9. Offene Punkte

- Strata ist ein Inferenzserver wie llama.cpp. Getestet wird zuerst nur mit llama.cpp; Strata wird geprüft, sobald es auf einem Rechner bereitsteht. Solange es die OpenAI-kompatible Chat-Schnittstelle anbietet, ist keine Anpassung nötig.
- Mindestqualität je Rolle: Die Schwellenwerte ergeben sich erst aus den ersten Messungen in Phase 3.
- Lizenz des Repositories: Es ist öffentlich, hat aber noch keine. Ohne Lizenz darf niemand den Code weiterverwenden.
