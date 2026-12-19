# Agento – Plan

Stand: 2026-12-18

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
- Die Kopie gibt es auch ohne Container (ab 0.7, Abschnitt 4.12): Sie trennt die Worker voneinander, der Container schützt den Rechner vor ihren Befehlen. Nur in Projekten mit weiteren Repositorys und in sehr großen arbeitet ein Worker direkt im Projekt.
- Jeder Worker erhält einen eigenen Container, der für die Dauer der Aufgabe lebt; in der Oberfläche lebt er so lange wie das Gespräch seines Agenten (Abschnitt 4.11). Shell-Befehle werden in den laufenden Container hineingereicht, statt pro Befehl einen neuen zu starten.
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

### 4.11 Mehrere Agenten gleichzeitig (Version 0.6)

Version 0.6 erfüllt die Abnahme von Phase 2 ohne Planer: Mehrere unabhängige Aufgaben laufen gleichzeitig, landen im Projekt, und die Slots des Modellservers sind dabei ausgelastet. `agento probe` und mehrere Endpunkte folgen nach Planer und Merge-Queue (Abschnitt 4.12).

**Umgesetzt** mit 0.6.0 (2026-12-18). Abnahme auf dem Testrechner mit Qwen 4 und `-np 2`, Container: `agento task` mit vier unabhängigen Aufgaben an einem Python-Projekt (Fehler beheben, Funktion ergänzen, Aufräumen, README). Alle vier landeten nach 62 s ohne Konflikt; die Slots waren bei voller Last zu 100 % und über den ganzen Lauf zu 81 % belegt, bei 96 Tokens/s. Danach liefen die 11 Tests im Projekt durch. Die Oberfläche wurde im Pseudoterminal mit dem echten Modell geprüft: zwei Agenten gleichzeitig, Meldungen, Ansicht „Aufgaben“, Konflikt zwischen Agenten, `/undo`, Strg+C, Wiederherstellen angehaltener Agenten und `/close`.

**Begriffe**

- Ein **Agent** ist ein Gespräch mit eigener Warteschlange, eigener Arbeitskopie und eigenem Container. Er bearbeitet seine Aufgaben nacheinander, Folgeaufgaben kennen sein Gespräch. Das ist der eine Agent aus 0.5, nur mehrfach.
- Ein **Worker** im Sinne von Abschnitt 4 ist der Lauf eines Agenten an einer Aufgabe.

**Grundsatz:** Agenten-Schleife und Übernahme (Beginn, Übernehmen, Zusammenführen, Zurücknehmen) bleiben, wie sie sind. Ein Agent ist ein nummerierter Datenordner, wie 0.5 ihn schon je laufender Instanz vergibt. Neu ist nur, was mit mehreren Agenten kaputtginge oder was die Abnahme messbar macht.

**Ablage auf der Platte**

- Unverändert: ein Ordner je Agent mit Kopie, eigenem Git-Repository und Gespräch. Neu ist nur eine leere Sperrdatei je Projekt im Datenordner. Es gibt keinen Umzug der Daten, und 0.5 kann die Daten von 0.6 noch lesen.
- Der Aufgabengraph braucht noch keine eigene Datei: Ohne Planer gibt es keine Abhängigkeiten, und die Aufgaben eines Agenten stehen schon in seiner `session.json`. `graph.json`, `deps` und `files` kommen mit dem Planer.
- Die Nummer eines Agenten ist die Nummer seines Ordners. Sie bleibt über Neustarts gleich.

**Übernahme nacheinander**

- Nur eine Aufgabe zur Zeit liest oder ändert das Projekt, in allen Agento-Prozessen dieses Rechners. Das regelt eine Projektsperre in zwei Stufen: erst eine Warteschlange im Prozess, dann die Dateisperre zwischen Prozessen. Die Reihenfolge, in der sie vergeben wird, ist die Merge-Queue von 0.6.
- Gehalten wird sie beim Erfassen des Projektstands zu Beginn einer Aufgabe, beim Übernehmen vom Zusammenführen bis zum Eintrag ins Protokoll und beim Zurücknehmen. Funktionen, die das Projekt berühren, verlangen einen Nachweis der Sperre als Parameter, damit der Compiler die Regel prüft.
- Der Name der Sperrdatei kommt vom kanonischen Projektpfad, damit zwei Schreibweisen desselben Ordners nicht gleichzeitig übernehmen.
- Ändert jemand eine Datei zwischen Zusammenführen und Schreiben, verweigert Git das Schreiben. Agento führt dann bis zu dreimal neu zusammen und lässt die Änderungen sonst offen in der Kopie.
- Die Wartezeit auf die Sperre wird gemessen. Die Oberfläche zeigt „wartet auf die Übernahme von Agent 2“.

**Konflikte zwischen Agenten** werden behandelt wie die zwischen Mensch und Agent in 0.5: Wer später übernimmt, hält an, das Projekt bleibt unverändert, „weiter“ führt zusammen, `/undo` verwirft. Die Konfliktmarker heißen künftig `project` statt `user`; offene Konflikte aus 0.5 bleiben erkannt. Agento zählt Konflikte, damit sich später entscheiden lässt, ob eine automatische Auflösung lohnt.

**`/undo`** wirkt auf den geöffneten Agenten und nimmt dessen letzte Übernahme zurück, auch wenn andere Agenten seitdem übernommen haben. Das geht, weil der Dreiwegevergleich gegen den aktuellen Stand läuft. Hat sich dieselbe Stelle seitdem geändert, ändert sich nichts. Beginnt ein Ordner ein neues Gespräch, leert sich sein Protokoll, damit ein neuer Agent nie die Arbeit eines früheren zurücknimmt.

**Container**

- In der Oberfläche lebt der Container so lange wie das Gespräch seines Agenten. Er startet mit dessen erster Aufgabe und endet mit `/close` oder mit Agento. Absichtlich gestartete Hintergrundprozesse bleiben so für Folgeaufgaben erhalten, wie in 0.5. Ohne Oberfläche lebt er je Aufgabe.
- Bauergebnisse (`CARGO_TARGET_DIR`, Python-Cache) und `HOME` mit `.local` liegen je Ordnernummer im Volume, damit gleichzeitige Builds und Installationen sich nicht stören. Download-Caches (Cargo-Registry, Go-Module, pip) bleiben geteilt.
- Einmalige Schritte laufen einmal unter einer Sperre: die Podman-Maschine starten, ein Image laden, das Volume anlegen. Danach starten Container gleichzeitig. Die Maschine hält erst beim Beenden von Agento an.
- Container tragen Labels mit Projekt, Prozess und Ordner. Beim Start räumt Agento liegengebliebene eigene Container auf.

**Ohne Container** (in 0.6; ab 0.7 gilt Abschnitt 4.12) arbeitet genau ein Agent direkt im Projekt, wie in 0.5: Eine Kopie trennt ohne Container nichts, und im Direktmodus lassen sich Änderungen nicht einem Agenten zuordnen. Kopien ohne Container gibt es nur über einen versteckten Schalter für Tests.

**Modell-Slots**

- Die Slotzahl kommt aus der Konfiguration, sonst von llama.cpp (`/props`, `total_slots`), sonst gilt 1.
- Die Slot-Grenze gehört dem Endpunkt und übersteht eine Neuverbindung.
- Teilen sich mehrere Slots einen gemeinsamen KV-Speicher, meldet jeder Slot den vollen Kontext. Dann teilt Agento das Kontextbudget je Agent durch die Slotzahl. Das wird auf dem Testrechner geprüft.
- Ein selbst gefundenes Modell startet weiter mit einem Slot. Ist mehr als ein Agent eingestellt, aber nur ein Slot da, sagt Agento, wie man `-np` im gemerkten Startbefehl ändert; selbst überschreibt es ihn nie (Abschnitt 5.2).
- Gemessen werden je Anfrage die Wartezeit auf einen Slot, die belegte Slotzeit, die Zeit bis zum ersten Token und die Cache-Treffer, die llama.cpp in `timings` meldet. Damit lässt sich prüfen, ob die Slots arbeiten oder nur Prompts neu lesen.

**Serverausfall:** Bei Verbindungsfehlern und 5xx wartet ein Agent („wartet auf den Modellserver“) und wiederholt denselben Schritt mit wachsendem Abstand bis 30 s. Einen selbst gestarteten llama.cpp startet Agento neu. 4xx bleibt ein Fehler, und 5xx wird nur begrenzt oft wiederholt, weil manche Server zu lange Kontexte so ablehnen. Sonst hielte jeder Ausfall alle Agenten einzeln an.

**Schwere Befehle**

- Jeder `shell`-Befehl wartet in einer Warteschlange mit `heavy` Plätzen, der Reihe nach. Der Platz wird erst genommen, wenn der Container bereit ist, und das Zeitlimit beginnt mit dem Platz.
- Standard für `heavy`: aus `podman info` bzw. `docker info` die Kerne und der Speicher der Laufzeit (unter Windows die der WSL-VM), ein Viertel davon, mindestens 1 und höchstens `workers`. Ohne Antwort ein Viertel der Kerne des Rechners.
- Die Wartezeit wird gemessen und angezeigt. Vorrang für kurze Befehle (Abschnitt 4.4) kommt erst, wenn die Messung zeigt, dass Warten zählt.

**Scheduler**

- Ohne Oberfläche: `agento task "A" "B" "C"` bearbeitet bis zu `workers` Aufgaben gleichzeitig, jede mit eigenem Agenten. Mit einer Aufgabe verhält es sich wie bisher. Jede Ausgabezeile trägt `[n]`. Am Ende steht je Aufgabe, ob sie gelandet ist, einen Konflikt hat, offen ist oder gescheitert ist, dazu die Auslastung. Der Exit-Code ist ungleich 0, wenn nicht alles gelandet ist. Offene Aufgaben kommen beim nächsten `agento` als angehaltene Agenten zurück.
- In der Oberfläche füllt der Scheduler freie Plätze, zuerst mit dem geöffneten Agenten, dann nach Nummer. Ein Agent startet, wenn er eine wartende Aufgabe hat, nicht angehalten ist, nicht gerade übernimmt, der Server bereit ist und weniger als `workers` Agenten laufen.
- Eine Regel gegen überlappende Dateien gibt es noch nicht, weil Aufgaben des Menschen keine `files` haben. Verschiedene Stellen derselben Datei führt der Dreiwegevergleich zusammen.
- `workers` ist standardmäßig die doppelte Slotzahl, mindestens 2 und höchstens 8: Mehr Agenten als Slots halten das Modell beschäftigt, aber jeder kostet eine Kopie und einen Container. Ohne Container gilt 1.
- `[exec]` steht in der Konfiguration des Benutzers. Die `agento.toml` eines Projekts darf die Werte nur senken, damit ein fremdes Repository die Maschine nicht überlastet.

**Oberfläche**

- Enter geht immer an den geöffneten Agenten, genau wie in 0.5: Während er arbeitet, kommt die Eingabe in seine Warteschlange.
- Ein zweiter Agent entsteht nur ausdrücklich: `/new`, während der geöffnete Agent arbeitet oder offene Änderungen hat, oder `/new <Aufgabe>`. Ruht der geöffnete Agent, beginnt `/new` wie bisher ein neues Gespräch, `/resume` holt das alte zurück. Der Platzhalter der Eingabe nennt das Ziel, etwa „Kommt nach der laufenden Aufgabe dran“ oder „Weiter mit Agent 2“.
- Die Ansicht „Aufgaben“ zeigt je Agent eine Kopfzeile mit Zustand und darunter seine Aufgaben. ↑↓ wählt einen Agenten, Enter öffnet ihn, Alt+1…9 öffnet direkt. Mit nur einem Agenten sieht alles aus wie in 0.5.
- Verlauf, Änderungen, Aktivitätszeile und Warteliste zeigen den geöffneten Agenten. Was andere melden (fertig, Fehler, Konflikt), steht in höchstens zwei Zeilen über der Eingabe, bis man den Agenten öffnet.
- Esc bricht nur den geöffneten Agenten ab. Strg+C bei leerer Eingabe beendet Agento erst beim zweiten Drücken, solange andere Agenten arbeiten.
- `/close` schließt einen ruhenden Agenten und gibt Ordner und Container frei.
- Die Statuszeile zeigt „3 arbeiten“ und die belegten Slots, sobald es mehr als einen Agenten oder Slot gibt.
- `/model`, `/server` und `/tools` gehen nur, wenn kein Agent arbeitet. `/steps`, `/network` und `/container` gelten ab der nächsten Aufgabe bzw. dem nächsten Container.
- Die Maus schaut zu, solange irgendein Agent arbeitet. Bei einem Konflikt zwinkert sie nicht.

**Speichern und Wiederherstellen**

- Je Ordner wie bisher. Das Gespräch wird während der Arbeit höchstens alle 2 s gespeichert, bei Eingabe, Ende und Beenden immer.
- Beim Start kommen alle unfertigen Ordner, die kein anderer Prozess hält, als angehaltene Agenten zurück. Ihr Container startet erst, wenn sie weiterarbeiten.
- Vor dem Schreiben ins Projekt merkt sich der Ordner Stand vorher und nachher. Endet Agento mitten in einer Übernahme, erkennt der nächste Start, ob alle Dateien der Übernahme schon den neuen Stand haben, und schließt sie dann ab. Andere Dateien dürfen sich inzwischen geändert haben, etwa durch einen anderen Agenten. In 0.5 entsteht dabei ein leerer Eintrag, und die Aufgabe lässt sich nicht mehr zurücknehmen.
- Beim Beenden wartet Agento bis zu 3 s auf laufende Übernahmen und zeigt das an.
- Kopien ruhender Ordner jenseits von `workers` löscht Agento beim Start, damit sich der Platz nicht füllt.

**Zwei Agento-Prozesse** am selben Projekt sind erlaubt, die Projektsperre ordnet ihre Übernahmen. Jeder Prozess hat dann seine eigene Slot-Grenze; das erkennt Agento nicht, die README sagt es.

**Abnahme**

- Auslastung bei voller Last ist die in diesen Zeiten belegte Slotzeit geteilt durch Slots mal die Zeit, in der mindestens so viele Agenten liefen oder bereit waren wie Slots. Nur die Slotzeit dieser Zeiten zählt, sonst läge der Wert über 100 %, wenn Slots weiterarbeiten, während weniger Agenten bereit sind. Bereit ist ein Agent in seiner Agenten-Schleife, außer während ein Befehl auf seinen Platz wartet; Warten auf einen Slot oder den Server zählt mit. Der Wert über den ganzen Lauf steht daneben, dazu Tokens je Sekunde.
- „Konfliktfrei“ heißt in 0.6: ohne Konflikt im Text. Ob Aufgaben zusammen bauen, prüft erst die Merge-Queue in Phase 3. Das Abnahmeskript lässt nach dem Landen trotzdem einmal Build und Tests im Projekt laufen.
- Gemessen wird auf dem Testrechner mit Qwen 4 und einem Startbefehl mit `-np 2` oder mehr.

**Tests**

- Ein Fake-Modellserver für Tests nimmt Anfragen gleichzeitig an, wählt die Antwort nach Aufgabe und Schritt, beantwortet `/props` und zählt gleichzeitige Anfragen.
- Der Abnahmetest läuft in CI auf Windows und Linux: `agento task` mit mehreren Aufgaben gegen den Fake, mit Kopien ohne Container über den Testschalter. Geprüft wird, dass alles landet, dass der Fake nie mehr gleichzeitige Anfragen sieht als Slots und diesen Höchstwert erreicht. Prozentwerte werden nicht geprüft, weil sie von der Zeit abhängen.
- Die Oberfläche testet ein Skript im Pseudoterminal wie bei 0.5, einmal mit dem Fake und einmal mit dem echten Modell.

**Einführung in Schritten.** Jeder Schritt hinterlässt ein lauffähiges Programm.

1. **Sicher für mehrere:** Projektsperre, Bau- und `HOME`-Ordner je Kopie, einmalige Container-Schritte, Maschine bis zum Ende. Dazu die Korrekturen an 0.5: Abbruch mitten in der Übernahme, eindeutige Namen beim sicheren Schreiben, der Platzhalter für `.git` liegt in der Kopie.
2. **Slots und Server:** Slotzahl von llama.cpp, Grenze am Endpunkt, Warten bei Serverausfall, Messung.
3. **Warteschlange:** `[exec]`, Plätze für `shell`, Messung der Wartezeit.
4. **Scheduler-Modul:** den Lauf einer Aufgabe, den es heute in Oberfläche und `agento task` je einmal gibt, zusammenführen, ohne neues Verhalten.
5. **`agento task "A" "B" "C"`:** Damit ist die Abnahme erfüllt, und diese Version ließe sich schon ausliefern.
6. **Oberfläche, Teil 1:** Zustand eines Agenten in eine eigene Struktur und Datei, mit genau einem Agenten und ohne neues Verhalten. Dabei wird `ui.rs` aufgeteilt.
7. **Oberfläche, Teil 2:** mehrere Agenten, Ansicht „Aufgaben“, Meldungen, `/close`.
8. README, Abnahme auf dem Testrechner, Release 0.6.0.

**Bewusst später:** `agento probe` und mehrere Endpunkte (0.7); `graph.json`, `deps`, `files` und Versuchslimit (mit dem Planer); Ergebnis-Cache, Vorrang in der Warteschlange und Merge-Checks (mit der Merge-Queue); `agento status` und `agento log`; automatische Auflösung von Konflikten, sobald gezählt ist, wie oft sie vorkommen.

### 4.12 Vom Gespräch zum Aufgabengraphen (0.6.1 bis 0.8)

Tests mit 0.6 auf einem Linux-Rechner ohne Container (2026-12-18) haben gezeigt, wo 0.6 hinter dem Konzept aus Abschnitt 4 zurückbleibt. Dieser Abschnitt legt fest, wie die Lücken geschlossen werden. Er ersetzt die Reihenfolge „`agento probe` mit 0.7“.

**Befunde und ihre Ursache**

| Befund | Ursache |
|---|---|
| Ohne Container arbeitet nur ein Agent, direkt im Projekt; angezeigt wird nur „ohne Container“ | Die Arbeitskopie hängt am Container |
| Zwei widersprechende Aufgaben melden beide „gelandet“, kein Konflikt | Keine Kopie, und `done` ist auch der Weg aufzugeben; jedes `done` zählt als Erfolg |
| Nach dem Schrittlimit liegt halbe Arbeit im Projekt | Keine Kopie; dazu eine Aufgabe, die für einen Worker zu groß war |
| Das Modell behauptet „8 parallele Prüfpfade“ | Es hat kein Mittel, Arbeit zu verteilen, und erfährt das nicht |
| Das Modell lobt sein Ergebnis falsch (weniger Zeilen, Verhalten unverändert) und ändert eine eingefrorene Datei | „Fertig“ ist die Selbstauskunft des Agenten; Abschnitt 4.7 und 4.8 fehlen noch |
| Befehle laufen ohne Grenze, Hilfsdateien bleiben in `/tmp` und im Projekt | Ohne Container gibt es keine Schutzstufe und keinen Hilfsordner |
| Ein Server auf Port 8090 wird nicht gefunden | Gesucht wird nur auf zwei festen Ports |
| „Bad substitution“, `cd . &&` vor jedem Befehl | Unter Linux startet Agento `sh` und sagt dem Modell zu wenig über die Umgebung |
| Der Kontext ist mal 524288, mal 65536 | Geteilt wird nur, wenn ein Startbefehl bekannt ist, und dann durch alle Slots |
| `agento --url … task` wird abgelehnt; je Start bleibt ein Statusordner liegen | Optionen sind doppelt definiert; der Ordner entsteht schon beim Start |

**Grundsätze**

- **Kopie und Container sind zweierlei.** Die Arbeitskopie trennt Worker voneinander und vom Projekt; sie ist die Grundlage von Übernahme, Konflikterkennung und Merge-Queue und gibt es deshalb immer. Der Container ist die Schutzgrenze für Befehle. Ohne ihn erreicht ein Befehl weiter den ganzen Rechner, aber er startet in der Kopie, und das Projekt ändert sich erst bei der Übernahme.
- **Eine Quelle für die Umgebung.** Shell, Schutzstufe, Slots, Kontext, Zahl der Worker und Hilfsordner werden einmal ermittelt. Startzeile, Systemprompt und Scheduler lesen dieselben Werte. Was eingeschränkt ist, wird mit Grund und Abhilfe gemeldet.
- **Agento misst, das Modell berichtet nur.** Was sich zählen lässt (Zeilen, Dateien, Ergebnis der Checks), zeigt Agento selbst an. Der Bericht eines Workers ist eine Angabe, kein Urteil.
- **Parallelität entsteht im Graphen.** Kein Modell startet Agenten. Ein Ziel wird in Aufgaben zerlegt, und der Scheduler vergibt sie an Worker.

**0.6.1: ehrliche Umgebung** (umgesetzt 2026-12-18, noch nicht mit Qwen 4 abgenommen). Kleine Korrekturen, ohne neues Konzept.

- *Serversuche:* Zuerst die laufenden llama.cpp-Prozesse des Benutzers und deren Port, dann die Standardports. Findet sich nichts, nennt die Meldung die geprüften Ports und `--url`.
- *Shell:* Ohne Container unter Linux `bash`, wenn vorhanden, sonst `sh` mit dem Hinweis, dass es keine Bash ist. Die Tool-Beschreibung sagt, dass jeder Befehl in einer neuen Shell beginnt und `cd` nicht erhalten bleibt.
- *Hilfsordner:* Jeder Agent hat einen Ordner für Probe-Skripte und Zwischenergebnisse neben seiner Kopie, als `TMPDIR` gesetzt und im Prompt genannt. Er wird geleert, wenn eine neue Aufgabe beginnt; eine fortgesetzte findet ihn vor. Im Container ist es `/tmp`.
- *Systemprompt:* Der Agent ist ein einzelner Agent und behauptet keine Parallelität; weitere startet der Mensch. Zahlen und Prüfungen nennt er nur, wenn er sie ausgeführt hat.
- *`done` mit Ergebnis:* Pflichtfeld `result` mit `done` oder `failed`. `failed` ist ein Fehlschlag: Die Änderungen bleiben offen, der Exit-Code ist ungleich 0.
- *Schrittlimit:* Standard 100. Fünf Schritte vor dem Ende erfährt es der Worker und schließt ab oder meldet `failed`. Derselbe Aufruf dreimal hintereinander mit demselben Ergebnis beendet die Aufgabe früher.
- *Kontext:* Dieselbe Rechnung mit und ohne Konfiguration; der Befehl des laufenden Servers wird dafür auch ohne gemerkten Startbefehl gelesen. Die Startzeile zeigt die Rechnung.
- *Startzeile von `agento task`:* Modell, Kontext, Slots, Zahl der Agenten und Schutzstufe, jeweils mit Grund, wenn der Wert eingeschränkt ist.
- *CLI:* Optionen gelten vor und hinter dem Unterbefehl.
- *Statusordner:* Entsteht mit der ersten Aufgabe. Ein Ordner ohne Gespräch und ohne Änderungen wird beim Beenden gelöscht. Ein Start im Home-Ordner oder in `/` wird abgelehnt, wenn es kein Projekt ist (kein `.git`, keine `agento.toml`).

**0.7: Worker und Merge-Queue.** 0.7.0 und 0.7.1 (beide 2026-12-18) enthalten, was unten als umgesetzt markiert ist; der Rest folgt in 0.7.x. Noch nicht mit Qwen 4 abgenommen.

- *Kopien immer* (umgesetzt). Die Ausnahmen für sehr große Projekte und Projekte mit weiteren Repositorys bleiben; dort arbeitet ein Worker im Projekt, und Agento sagt es. Von Git ignorierte Ordner fehlen in der Kopie wie bisher im Container; der Prompt sagt es.
- *Schutzstufen* (umgesetzt): Container, sonst unter Linux `bwrap`, wenn installiert und erlaubt (schreibbar sind nur Kopie und Hilfsordner, kein Netzwerk, Schlüssel im Home-Ordner und Sockets anderer Programme verborgen), sonst keine. Die Stufe steht in der Statuszeile. Offen: Ohne Stufe nennt Agento einmal den Befehl, der Podman installiert.
- *`graph.json`* (umgesetzt) je Projekt, neben den Ordnern der Agenten, mit `id`, `parent`, `description`, `deps`, `files`, `status`, `attempts` und `result`; `role` und `acceptance` kommen mit dem Planer. `agento task "A" "B"` trägt seine Aufgaben ein, `agento run` bearbeitet, was wartet, `agento status` zeigt den Stand. Jede Änderung liest und schreibt die Datei unter einer Sperre, damit mehrere Agento-Prozesse sie teilen können. Ein neuer Lauf beginnt eine neue Liste, sobald die alte erledigt ist. Die Eingaben der Oberfläche folgen.
- *Anläufe* (umgesetzt): Am Schrittlimit und nach einem Konflikt nimmt derselbe Agent seine Aufgabe wieder auf, bis zu `limits.attempts` Mal. Er kennt sein Gespräch, und seine Änderungen liegen noch in seiner Kopie. Ein Konflikt wird so vom späteren Agenten aufgelöst, statt auf den Menschen zu warten. Eine neue Aufgabe für einen frischen Worker entsteht daraus erst mit dem Planer.
- *Worker:* ein Lauf an genau einer Aufgabe in eigener Kopie, mit dem Kurzbericht als Ergebnis. Der Agent aus 0.6 bleibt als Gespräch des Menschen bestehen und ist ein Worker mit Vorgeschichte.
- *Scheduler* (umgesetzt für `agento task` und `agento run`): Abhängigkeiten, keine gleichzeitigen Aufgaben mit überlappenden `files`; was auf einer gescheiterten Aufgabe aufbaut, scheitert mit. Die Oberfläche trägt ihre Aufgaben noch nicht in den Graphen ein, und `deps` und `files` füllt erst der Planer.
- *Merge-Queue:* einzeln auf den neuen Stand bringen, die Checks aus `[checks]` in der Kopie ausführen, übernehmen. Rote Checks lassen die Aufgabe offen und zählen als Versuch. Ein Konflikt erzeugt eine Aufgabe zur Auflösung, statt auf den Menschen zu warten; nach dem Versuchslimit wird er gemeldet.
- *Geschützte Pfade* (umgesetzt): `[protect] paths` in der `agento.toml`. `write` und `edit` lehnen sie ab, und die Übernahme prüft sie noch einmal, weil ein Befehl sie umgehen kann.
- *`AGENTO.md`* (umgesetzt) kommt in den Kontext jedes Workers (Abschnitt 4.9).
- *Gemessene Abschlusszeile* (umgesetzt für `agento task`; in der Oberfläche offen): Dateien und Zeilen netto.
- *Checks vor dem Abschluss* (umgesetzt): Meldet ein Worker eine Aufgabe mit Änderungen fertig, laufen die Befehle aus `[checks]` in seiner Kopie, `build` zuerst. Ein roter Check ist die Antwort auf sein `done`; nach drei Anläufen scheitert die Aufgabe. Befehle mit Platzhalter wie `{package}` warten auf Aufgaben mit `files`. Die Merge-Queue wiederholt die Checks später auf dem neuen Stand.
- *`agento doctor`* (umgesetzt in 0.7.1) zeigt die Umgebung mit Begründung und startet dabei nichts. *`agento clean`* (umgesetzt in 0.7.1) löscht für das aktuelle Projekt die Ordner ohne offene Arbeit und eine erledigte Aufgabenliste. Offen: Ordner von Projekten finden und löschen, die es nicht mehr gibt.

**0.8: Planer und Prüfung.**

- *Planer* (umgesetzt in 0.8.0 für `agento task` und in 0.8.2 für die Oberfläche als `/plan <Ziel>` mit `/go`; dort bleibt eine Eingabe ohne Befehl das Gespräch mit dem geöffneten Agenten, weil Nachfragen und Korrekturen keine neuen Ziele sind): Jede Eingabe geht an den Planer. Er liest, schreibt nicht und erzeugt Aufgaben mit Akzeptanzkriterien, `deps` und `files`. Eine kleine Aufgabe wird zu genau einer Aufgabe und startet ohne Freigabe; mehrere Aufgaben zeigt Agento als Plan zur Freigabe. Die Berichte der Worker kommen in den Kontext des Planers zurück.
- *Reviewer* (umgesetzt in 0.8.1 für `agento task`, noch ohne Budgets): prüft den Diff gegen Aufgabe und `AGENTO.md`, ohne den Bericht des Workers zu kennen. Er kommt nach den Checks des Projekts, liest nur und führt nichts aus. Mängel gehen an denselben Worker zurück und zählen als Anlauf. Kommt er zu keinem Urteil, gilt die Änderung als angenommen. `review = false` unter `[limits]` schaltet ihn ab.
- *Schlussprüfung* (umgesetzt in 0.8.1): Ist ein Plan aus mehreren Aufgaben gelandet, prüft der Planer das Projekt gegen das Ziel und plant, was noch fehlt. Sie teilt sich die eine Runde mit der Rückgabe.
- *Zusammenhang* (umgesetzt in 0.8.1): Der Worker eines Plans aus mehreren Aufgaben bekommt das Ziel des Benutzers mit, als Zusammenhang und mit dem Hinweis, nur seine Aufgabe zu tun.
- *Budgets* nach Abschnitt 4.8, zuerst Codezeilen und Abhängigkeiten.
- *Rückgabe* (umgesetzt in 0.8.0): Eine Aufgabe, die ihr Versuchslimit erreicht, geht mit den Fehlerberichten an den Planer, der sie kleiner zerlegt oder dem Menschen meldet. Der Planer plant je Lauf höchstens einmal neu; die neuen Aufgaben laufen ohne weitere Freigabe.

**Grundsätze für Planer und Prüfung** (aus dem Vergleich mit dem Schema des Benutzers vom 2026-12-19, das erst am Ende zusammenführt und zweimal prüft):

1. Zusammengeführt wird nach jeder Aufgabe, nicht am Schluss. Eine spätere Aufgabe baut auf dem auf, was schon im Projekt ist, und Konflikte fallen einzeln an.
2. Der Plan legt fest, worauf eine Aufgabe aufbaut und welche Dateien sie ändert.
3. Jede Schleife hat ein Ende: Anläufe je Aufgabe, eine Runde Neuplanung, danach die Meldung an den Menschen.
4. Mängel am Ganzen gehen an den Planer, nicht direkt an die Worker: Er kennt das Ziel und schreibt daraus Aufgaben.
5. Erst Befehle, dann ein Modell: Build und Tests sind die harte Schranke, der Reviewer kommt danach. Ein Modell als Prüfer kann falsch durchwinken und Mängel erfinden; deshalb lässt es sich abschalten und steht guter Arbeit im Zweifel nicht im Weg.
6. Der Mensch gibt einen Plan aus mehreren Aufgaben frei. Offen: Rückfragen des Planers bei einem unklaren Ziel.
7. Ein kleines Ziel ist eine Aufgabe: kein Plan zur Freigabe, keine Schlussprüfung, nur der Reviewer.
8. Was geprüft wird, steht im Plan: `acceptance` je Aufgabe. Offen: prüfbare Kriterien für das Ziel als Ganzes, gegen die die Schlussprüfung prüft.

**Danach:** `agento probe` und mehrere Endpunkte.

**Tests**

- Der Lauf ohne Container ist der Normalfall eines neuen Benutzers und wird in CI geprüft wie der mit Container, ohne Testschalter.
- Szenarien gegen den Fake-Server: zwei widersprechende Aufgaben, Schrittlimit, `failed`, Server auf fremdem Port, Optionen vor dem Unterbefehl, kein Statusordner ohne Aufgabe.
- Feste Probeaufgaben mit Qwen 4 bei jeder Version: eine unlösbare Aufgabe (erwartet `failed`), eine geschützte Datei (bleibt unverändert), ein Umbau mit Vorher-Nachher-Test.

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

**Mehrere Agenten (0.6):** Die Ansicht „Aufgaben“ zeigt eine Zeile je Agent, und der Verlauf gilt für den geöffneten. Einzelheiten in Abschnitt 4.11.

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

[exec]                  # im Projekt nur zum Senken
workers = 4             # Agenten gleichzeitig, Standard: doppelte Slotzahl
heavy = 2               # gleichzeitige schwere Befehle

[roles]                 # optional, sonst automatische Zuteilung
# planner = "<Modellname>"

[checks]
build = "cargo build"
test = "cargo test"
test_scoped = "cargo test -p {package}"
lint = "cargo clippy -- -D warnings"

[limits]
steps = 100             # Schritte je Aufgabe
# attempts = 3          # Versuche je Aufgabe, ab Phase 3
```

## 6. Technische Umsetzung

Ein einzelnes Crate mit Modulen. Ein Workspace kommt erst, wenn es einen konkreten Grund gibt.

```
src/
  main.rs        CLI
  task.rs        `agento task`: Aufgaben ohne Oberfläche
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
| 2 | Gespeicherter Zustand, Arbeitskopien und Container (0.4, 0.5); mehrere Agenten mit Scheduler, Warteschlange und Zeitmessung (0.6, Abschnitt 4.11); `agento probe` für Erkennung und Geschwindigkeit, mehrere Endpunkte (nach Phase 3, Abschnitt 4.12) | Mehrere unabhängige Aufgaben laufen parallel und landen konfliktfrei im Projekt; die Modell-Slots sind dabei durchgehend ausgelastet |
| 3 | Ehrliche Umgebung (0.6.1), Worker und Merge-Queue (0.7), Planer, Freigabe, Reviewer, Verifikation (0.8, Abschnitt 4.12); Qualitätsmessung und automatische Rollenzuteilung | Ein Ziel wird geplant, freigegeben, umgesetzt, geprüft und integriert |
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
