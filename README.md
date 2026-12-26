<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/logo-dark.svg">
  <img src="assets/logo-light.svg" alt="Agento" width="300">
</picture>

### Coding-Agent für lokale Modelle

Du beschreibst eine Aufgabe. Agento liest den Code, ändert Dateien, führt Befehle aus und prüft das Ergebnis.<br>
Das Modell läuft auf deinem Rechner.

[![Release](https://img.shields.io/github/v/release/MD220411/Agento?label=Release&color=3d73b3)](https://github.com/MD220411/Agento/releases/latest)
![Plattformen](https://img.shields.io/badge/Plattformen-Linux%20%C2%B7%20Windows-555555)

[Installation](#installation) · [Benutzung](#benutzung) · [Arbeitskopie](#arbeitskopie) · [Mehrere Agenten](#mehrere-agenten) · [Container](#container) · [Oberfläche](#oberfläche) · [Tasten und Befehle](#tasten-und-befehle) · [Der Planer](#der-planer) · [Konfiguration](#konfiguration) · [Lizenz](#lizenz)

</div>

<br>

<div align="center">
<img src="assets/screenshot.png" alt="Die Oberfläche von Agento: links der Verlauf mit einer fertigen und einer laufenden Aufgabe, rechts die Übersicht mit Aufgaben und geänderten Dateien" width="900">
<br>
<sub>Die Oberfläche bei der Arbeit, mit Beispieldaten</sub>
</div>

<br>

<table>
<tr><td><b>Lokal</b></td><td>

Arbeitet mit llama.cpp oder jedem Server mit OpenAI-kompatibler Schnittstelle.

</td></tr>
<tr><td><b>Ohne Einrichtung</b></td><td>

Findet `llama-server` und GGUF-Modelle, startet den Server selbst und beendet ihn wieder.

</td></tr>
<tr><td><b>Abgeschirmt</b></td><td>

Befehle des Agenten laufen in einem Container mit Podman oder Docker, der nur das Projekt sieht und kein Netzwerk hat.

</td></tr>
<tr><td><b>Rücknehmbar</b></td><td>

Der Agent arbeitet in einer Kopie. Erst fertige Aufgaben kommen ins Projekt, `/undo` nimmt sie zurück, auch ein ganzes Ziel.

</td></tr>
<tr><td><b>Parallel</b></td><td>

Ein Planer teilt große Ziele von selbst in Aufgaben auf. Mehrere Agenten bearbeiten sie gleichzeitig, jeder in seiner eigenen Kopie.

</td></tr>
<tr><td><b>Übersichtlich</b></td><td>

Oberfläche im Terminal mit Verlauf, Git-Diffs der Änderungen und Warteschlange für weitere Aufgaben.

</td></tr>
<tr><td><b>Ein Programm</b></td><td>

Eine einzelne Datei für Linux und Windows, die sich selbst aktualisiert. Für Skripte: `agento task "…"`.

</td></tr>
</table>

## So arbeitet Agento

```mermaid
flowchart LR
    A([Deine Aufgabe]) --> B{{Agento}}
    B <--> M[(Lokales Modell)]
    B --> R[lesen · suchen]
    B --> W[schreiben · ändern]
    B --> S[Befehle im Container]
    R --> K[(Arbeitskopie)]
    W --> K
    S --> K
    K -- fertig --> E([Dein Projekt])
```

Stand: Mehrere Agenten arbeiten gleichzeitig, jeder in seiner eigenen Kopie des Projekts und, wenn Podman oder Docker installiert ist, mit Befehlen in seinem eigenen Container. Fertige Aufgaben kommen nacheinander ins Projekt. Ein [Planer](#der-planer) sieht sich dein Ziel zuerst an und teilt ein großes in Aufgaben auf.

> [!WARNING]
> Ohne [Podman, Docker oder unter Linux Bubblewrap](#container) laufen Befehle des Agenten mit den Rechten deines Benutzers. Sie beginnen zwar in seiner [Arbeitskopie](#arbeitskopie), erreichen aber alles auf dem Rechner. Sichere den Stand dann vorher in Git.

## Installation

Agento braucht ein Modell: [llama.cpp](https://github.com/ggml-org/llama.cpp) mit einem GGUF-Modell auf diesem Rechner oder einen erreichbaren Server mit OpenAI-kompatibler Schnittstelle. Dazu gehört [Git](https://git-scm.com) ab Version 2.26: Ohne Git gibt es keine Arbeitskopie, kein `/undo` und keine Anzeige der Änderungen. Mit [Podman oder Docker](#container) laufen die Befehle des Agenten abgeschirmt.

**Linux (x86_64)**

```sh
mkdir -p ~/.local/bin
curl -fL -o ~/.local/bin/agento https://github.com/MD220411/Agento/releases/latest/download/agento-x86_64-unknown-linux-musl
chmod +x ~/.local/bin/agento
```

`~/.local/bin` muss im `PATH` liegen.

**Windows (x86_64)**, in der PowerShell:

```powershell
$dir = "$env:LOCALAPPDATA\Programs\agento"
New-Item -ItemType Directory -Force $dir | Out-Null
Invoke-WebRequest https://github.com/MD220411/Agento/releases/latest/download/agento-x86_64-pc-windows-msvc.exe -OutFile "$dir\agento.exe"
```

Der Ordner muss im `PATH` liegen. Alle Versionen ab 0.9.2 stehen unter [Releases](https://github.com/MD220411/Agento/releases).

Aktualisieren:

```sh
agento update           # neueste Version installieren
agento update --check   # nur nachsehen
```

## Benutzung

Im Projektverzeichnis:

```sh
agento
```

Das öffnet die Oberfläche und startet llama.cpp, falls es noch nicht läuft. Schreib dort, was du willst, und sende es mit Enter. Das geht schon, während das Modell lädt. Mehr braucht es nicht, denn ein [Planer](#der-planer) sieht sich die Eingabe zuerst an:

- **Kleiner Wunsch oder Frage:** Darum kümmert sich gleich der Agent deines Gesprächs.
- **Großes Ziel:** Der Planer teilt es in Aufgaben auf, und [mehrere Agenten](#mehrere-agenten) beginnen sofort. Dein Gespräch zeigt, wie viele Aufgaben fertig sind, und am Ende, was aus dem Ziel geworden ist.
- **Unklares Ziel:** Der Planer fragt vorher nach. Deine nächste Eingabe ist die Antwort; Enter ohne Text überlässt ihm die Entscheidung.

Hat dein Projekt noch keine [Checks](#checks), fragt Agento nach der ersten übernommenen Änderung, ob es ab jetzt vor jeder Übernahme passende Befehle ausführen soll, etwa `cargo test`. Enter genügt als Ja.

So greifst du ein:

- **Anhalten:** Esc hält die Arbeit an, bei einem großen Ziel alle seine Agenten.
- **Weitermachen:** Enter ohne Text macht dort weiter, auch nach einem Fehler oder einem Neustart.
- **Korrigieren:** Schreib einfach, was anders werden soll. Nach dem Anhalten gilt das anstelle der angehaltenen Arbeit, nach einer fertigen Aufgabe geht das Gespräch damit weiter.
- **Zurücknehmen:** `/undo` nimmt die letzte Aufgabe zurück, ein Ziel mit allen seinen Aufgaben. Ein laufendes hältst du vorher mit Esc an.
- **Schon weiterschreiben:** Eingaben während der Arbeit warten, bis sie dran sind. Strg+P holt die letzte davon ins leere Eingabefeld zurück, Esc beim Anhalten die erste.

Ist eine Aufgabe fertig, bleiben im Verlauf die Frage, die Antwort und die geänderten Dateien stehen. Strg+O zeigt jeden Schritt, die Ansicht „Änderungen“ die Diffs.

### Start von llama.cpp

1. Läuft schon ein Server, benutzt Agento ihn. Ohne eingestellte Adresse sucht es auf Port 8080 und 9931, den Standardports von llama.cpp, und danach dort, wo ein laufender `llama-server` laut seinem Startbefehl lauscht.
2. Sonst führt es den gemerkten Startbefehl aus.
3. Ist keiner bekannt, sucht es `llama-server` und GGUF-Modelle an den üblichen Orten. Ein einziges Modell startet sofort, bei mehreren wählst du.

**llama.cpp ist schon eingerichtet?** Starte es einmal wie gewohnt und öffne dann `agento`. Agento übernimmt Programm, Parameter, Arbeitsverzeichnis und llama.cpp-Umgebungsvariablen und startet den Server ab dann genauso.

Beim Schließen beendet Agento nur den Server, den es selbst gestartet hat. Der Startbefehl steht in deiner eigenen Konfiguration, `~/.config/agento/agento.toml` oder unter Windows `%APPDATA%\agento\agento.toml`:

```toml
[[endpoint]]
url = "http://127.0.0.1:8080/v1"
start = ["llama-server", "-m", "/models/qwen4.gguf", "--port", "8080", "--jinja"]
```

Agento überschreibt einen gemerkten Befehl nie. Zum Ändern die Datei bearbeiten oder `start` löschen. Daneben liegt `server.log` mit der Ausgabe des letzten Starts.

Antwortet der Server nicht mehr, wartet der Agent bis zu 15 Minuten auf ihn und wiederholt dann denselben Schritt; einen Server, den Agento selbst gestartet hat, startet es dabei neu. Meldet der Server einen Fehler (5xx) oder bricht er eine Antwort ab, etwa weil er einen Tool-Aufruf des Modells nicht lesen kann, versucht der Agent es bis zu fünfmal. Lehnt der Server eine Anfrage danach oder gleich ab, kürzt der Agent das Gespräch und fragt noch einmal, denn oft war es zu lang. Kam eine Antwort ohne lesbaren Tool-Aufruf, verlangt er beim nächsten Mal einen vom Server (`tool_choice`); lehnt der Server das ab, geht es ohne diese Vorgabe weiter.

Ein Server auf einem anderen Rechner oder mit anderer Software (OpenAI-kompatible Schnittstelle) braucht nur die Adresse:

```sh
agento --url http://192.168.0.20:8080/v1
```

### Wie viel Kontext Agento braucht

Es zählt der Kontext je Slot, bei llama.cpp also `-c` geteilt durch `-np`.

| Kontext je Slot | Wofür er reicht |
|---|---|
| 8k | kleine, klar begrenzte Aufgaben in wenigen Dateien |
| 16k | dasselbe mit etwas Luft; größere Aufgaben gelingen starken Modellen, brauchen aber viele Schritte |
| **32k** | **empfohlen:** auch Aufgaben, die mehr lesen müssen, als auf einmal in den Kontext passt |
| 64k und mehr | viele Dateien auf einmal; das hilft vor allem schwächeren Modellen |

Eine Aufgabe darf länger werden als der Kontext. Wird es eng, entfernt Agento zuerst alte Tool-Ausgaben, dann alte Arbeitsschritte; deine Aufgabe bleibt stehen. Was das Modell danach noch einmal braucht, muss es neu lesen. Deshalb dauern große Aufgaben mit wenig Kontext länger, und schwächere Modelle übersehen eher etwas. Große Ziele teilt der [Planer](#der-planer) auf; bei einem schwächeren Modell hilft es, selbst kleinere Schritte vorzugeben.

Gemessen mit `gpt-oss-20b` und `Qwen4-35B-A3B` an einem Projekt mit 3.000 Zeilen, rund 30.000 Tokens, in dem zehn Fehler zu finden waren: Mit 32k behob `Qwen4-35B-A3B` alle zehn und `gpt-oss-20b` vier bis sechs, mit 8k waren es fünf und höchstens zwei.

### Arbeitskopie

Der Agent arbeitet nicht in deinem Projekt, sondern in einer Kopie davon. Du kannst währenddessen weiterarbeiten.

- **Fertig:** Die Änderungen kommen ins Projekt, uncommittet wie von Hand. Hast du dieselbe Datei an anderer Stelle geändert, bleibt beides erhalten. `/undo` nimmt die Aufgabe zurück, auch was Befehle geändert haben.
- **Angehalten oder gescheitert:** Dein Projekt bleibt, wie es ist. Enter setzt die Arbeit fort, `/apply` übernimmt den Zwischenstand, `/undo` verwirft ihn.
- **Dieselbe Stelle geändert:** Dein Projekt bleibt, wie es ist, und der Agent führt beide Fassungen in seiner Kopie zusammen. Gelingt ihm das nicht, hält er an: Enter lässt es ihn noch einmal versuchen, `/undo` verwirft seine Änderungen.

Auch das Gespräch liegt auf der Platte. War beim Beenden etwas unfertig, geht es beim nächsten Start dort weiter. Ein abgeschlossenes Gespräch holt `/resume` zurück.

Ignorierte Ordner wie `node_modules` oder `build` gehören nicht zum Ergebnis: Was der Agent dort anlegt, bleibt in der Kopie. Unter Linux bekommt er vorhandene Paketordner mit, unter Windows muss er sie neu installieren. Ignorierte Einzeldateien bis 1 MB, etwa `.env`, sind in der Kopie enthalten.

Die Kopie gibt es auch ohne Container: Sie hält die Arbeit der Agenten auseinander, der Container schützt den Rechner vor ihren Befehlen. Ohne Kopie, also direkt im Projekt, arbeitet der Agent ohne Git, bei Submodulen und weiteren Repositorys im Projekt sowie ab 50.000 Dateien oder 1 GB. Agento weist beim Start darauf hin. Was der Agent ändert, steht dann sofort im Projekt, auch wenn du ihn anhältst; `/undo` und den [Prüfer](#der-planer) gibt es nicht, und die Aufgaben eines großen Ziels laufen nacheinander.

Kopien und Gespräche liegen unter `~/.local/share/agento`, unter Windows in `%LOCALAPPDATA%\agento`. Sie lassen sich jederzeit löschen, solange Agento nicht läuft; offene Änderungen und Gespräche gehen dabei verloren.

### Mehrere Agenten

Ein Agent ist ein Gespräch mit eigener Warteschlange, eigener Arbeitskopie und, wenn es Container gibt, eigenem Container. Teilt der Planer ein großes Ziel auf, bekommt jede Aufgabe von selbst einen Agenten.

- **Einen weiteren Agenten** öffnet `/new`, während der geöffnete arbeitet oder offene Änderungen hat; `/new <Aufgabe>` gibt ihm gleich eine Aufgabe, etwa ein zweites Ziel neben dem ersten. Ruht der geöffnete Agent, beginnt `/new` ein neues Gespräch.
- **Eingaben** gehören immer zum geöffneten Agenten. Arbeitet er, warten sie bei ihm.
- **Wechseln:** Alt+1 … 9 öffnet den Agenten mit dieser Nummer. Die Ansicht „Aufgaben“ zeigt alle Agenten mit ihren Aufgaben; ↑↓ wählt, Enter öffnet.
- **Meldungen** anderer Agenten (fertig, Fehler, Konflikt, Frage) stehen über der Eingabe, bis du den Agenten öffnest.
- **Fertig** gewordene Aufgaben kommen nacheinander ins Projekt; ist seit ihrem Beginn etwas anderes dazugekommen, laufen die [Checks](#konfiguration) vorher noch einmal. Haben zwei Agenten dieselbe Stelle geändert, führt der spätere beides zusammen wie bei einer Änderung von dir.
- **`/undo`** nimmt die letzte Aufgabe des geöffneten Agenten zurück, auch wenn andere seitdem etwas übernommen haben. Im Gespräch eines Ziels gehen dessen Aufgaben zurück, die letzte zuerst, auch die schon geschlossener Agenten. Ist eine Stelle seitdem verändert, bleiben diese Aufgabe und alle früheren im Projekt, und Agento nennt ihre Dateien. Gehören die Ordner der Agenten inzwischen anderen Aufgaben, lässt sich das Ziel nicht mehr zurücknehmen. Endet Agento mittendrin, sagt es dir das beim nächsten Start, und `/undo` führt es dort zu Ende.
- **Esc** hält nur den geöffneten Agenten an, im Gespräch eines Ziels alle, die daran arbeiten. Hältst du einen einzelnen davon an, arbeiten die anderen weiter, und das Ziel wartet auf ihn.
- **Beenden:** Strg+C beendet Agento erst beim zweiten Mal, solange andere arbeiten. `/close` schließt einen ruhenden Agenten und gibt Kopie und Container frei. Agenten, die ihren Teil eines Ziels erledigt haben und die du nie geöffnet hast, schließt Agento später selbst.
- **Beim nächsten Start** kommen unfertige Agenten angehalten zurück. Enter setzt den geöffneten fort, im Gespräch eines Ziels alle, die daran arbeiten.

Wie viele gleichzeitig arbeiten, hängt von den Slots des Modellservers ab, bei [mehreren Servern](#mehrere-modellserver) von allen zusammen: Agento fragt llama.cpp danach und lässt doppelt so viele Agenten arbeiten, mindestens 2 und höchstens 8. Mehr Slots gibt `-np` im Startbefehl, etwa `-np 2`; jeder Slot bekommt dabei seinen Teil von `-c`. Ein Server, der keine Slots nennt, etwa vLLM, bekommt eine Anfrage nach der anderen, bis [`agento probe`](#messen) gemessen hat, wie viele gleichzeitig lohnen. Ohne Arbeitskopie arbeitet nur ein Agent, direkt im Projekt.

Befehle wie Builds und Tests warten in einer gemeinsamen Warteschlange, damit mehrere Agenten den Rechner nicht überlasten. Die Zahl der Plätze richtet sich nach Kernen und Speicher von Podman oder Docker. Die Statuszeile zeigt, wie viele Agenten arbeiten und wie viele Slots aller Modellserver belegt sind; worauf ein Agent gerade wartet, steht in seiner Aktivitätszeile.

Auch ohne Oberfläche arbeiten mehrere Agenten gleichzeitig:

```sh
agento task --no-plan "Schreibe Tests für parse" "Dokumentiere die Konfiguration" "Räume die Warnungen auf"
```

Mit `--no-plan` ist jeder Text eine Aufgabe. Ohne den Schalter zerlegt der [Planer](#der-planer) die Ziele selbst.

Jede Zeile trägt die Nummer ihres Agenten. Am Ende steht je Aufgabe, ob sie gelandet ist, einen Konflikt hat, offen ist oder gescheitert ist, dazu die Auslastung der Slots. Der Exit-Code ist 0, wenn alles gelandet ist.

Zwei Agento-Fenster am selben Projekt sind möglich; ihre Übernahmen kommen nacheinander. Jedes Fenster zählt die Slots aber für sich.

### Mehrere Modellserver

Stehen in der Konfiguration mehrere Server, arbeiten sie zusammen, in der Oberfläche wie bei `agento task` und `agento run`:

```toml
[[endpoint]]
url = "http://127.0.0.1:8080/v1"      # dieser Rechner, llama.cpp

[[endpoint]]
url = "http://192.168.0.20:8000/v1"   # ein zweiter Rechner, etwa mit vLLM
```

- Es gelten die Server des Projekts, sonst die deiner eigenen Konfiguration. `--url` wählt einen einzelnen, mit dem, was die Konfiguration über ihn sagt.
- Der erste ist der Hauptserver: Nur ihn sucht oder startet Agento selbst, und auf ihm arbeiten Planer und Prüfer. Die anderen müssen schon laufen. Wer beim Start nicht antwortet, bleibt für diesen Lauf draußen; in der Oberfläche fragt `/tools` ihn neu und legt dabei den Tool-Modus aller Server fest.
- Jede Aufgabe bekommt einen Server und bleibt bei ihm, auch über ihre Anläufe: Er hat den Anfang ihres Gesprächs im Cache, und das Gespräch ist in seinem Tool-Modus aufgezeichnet. Eine neue Aufgabe geht zum ersten Server in der Liste mit einem freien Slot; sind alle belegt, zu dem mit den wenigsten Agenten je Slot.
- Es arbeiten doppelt so viele Agenten wie alle Server zusammen Slots haben, höchstens 8. Tool-Modus, Kontext und Slots gelten je Server. `--tools` gilt für alle, `--model` und `--context` für den ersten.
- Fällt ein Server während der Arbeit aus, warten seine Agenten auf ihn, wie bei einem einzelnen Server. Neue Aufgaben gehen an die anderen, bis er wieder antwortet.
- `agento doctor` prüft jeden Server, `agento probe` misst sie nacheinander.
- In der Oberfläche geht jede Aufgabe eines Gesprächs an den Server zurück, auf dem es läuft, auch nach einem Neustart; einen Platz belegt es dort nur, während eine Aufgabe läuft. Ist der Server nicht mehr dabei, etwa nach `/model` oder `/server`, geht das Gespräch an einen Server im selben Tool-Modus, und Agento sagt das; gibt es keinen, beginnt ein neues Gespräch.
- In der Oberfläche beginnen Aufgaben, sobald jeder Server geantwortet hat oder ausgefallen ist. Die Statuszeile nennt Modell und Server des geöffneten Gesprächs und die belegten Slots aller Server, die Ansicht „Aufgaben“ bei mehreren Agenten den Server jedes Gesprächs.
- `/model` und `/server` wechseln den Hauptserver. `/tools` gilt für alle Server und fragt die anderen neu, `/save` schreibt alle.

### Container

Ist Podman oder Docker installiert, führt Agento Befehle des Agenten in einem Container aus. Dort gilt:

- Sichtbar ist nur die Arbeitskopie des Projekts, unter `/work`. Deine übrigen Dateien, Umgebungsvariablen und Programme gibt es dort nicht.
- Das Netzwerk ist aus. `/network an` schaltet es ein, zum Beispiel um Pakete zu laden. Bleibt eine Aufgabe unfertig und fehlte einem Befehl das Internet, weist Agento darauf hin.
- `.git` ist nur lesbar, weil Git dort hinterlegte Programme später außerhalb ausführt. Committen musst du deshalb selbst.
- Pakete, Caches und Bauergebnisse liegen je Projekt in einem eigenen Volume, nicht im Projektordner, und bleiben erhalten.

Der Container startet im Hintergrund und endet mit Agento, auch wenn es abstürzt. Beim ersten Mal lädt Agento das passende Image (300 bis 600 MB): `rust`, `golang` oder `node`, je nach Projekt, sonst `python`. Darin stecken auch Git, ein C-Compiler und `make`.

**Podman einrichten:**

```sh
sudo apt install podman            # Debian, Ubuntu; sonst mit dem Paketmanager deines Systems

winget install RedHat.Podman       # Windows
podman machine init                # Windows, einmalig: richtet eine Linux-Umgebung in WSL ein
```

Unter Windows startet Agento die Linux-Umgebung bei Bedarf und beendet sie danach wieder. Speicherplatz gibst du mit `podman volume prune -a` (Caches der Projekte) und `podman image prune -a` (Images) frei.

**Einstellen:**

```toml
[sandbox]
image = "docker.io/library/rust:slim"   # auch in der agento.toml des Projekts
network = true                          # nur in deiner eigenen Konfiguration
runtime = "docker"                      # nur in deiner eigenen: "podman", "docker", "bwrap" oder "none"
```

**Ohne Podman und Docker** schirmt Agento Befehle unter Linux mit Bubblewrap (`bwrap`) ab, wenn es installiert ist: Sie sehen die Programme und Dateien des Rechners, schreiben aber nur in den Arbeitsordner des Agenten und nach `$TMPDIR`, haben kein Netzwerk und kommen nicht an `~/.ssh`, `~/.gnupg`, Cloud-Zugänge und Variablen mit Tokens. Das schützt weniger als ein Container, der nur das Projekt zeigt: Deine übrigen Dateien bleiben lesbar. In der Statuszeile steht dann `bwrap`. `runtime = "bwrap"` verlangt diese Stufe und bricht ab, wenn sie nicht geht.

Für einen einzelnen Lauf gibt es `--network` und `--no-container`, in der Oberfläche `/network` und `/container`. Ist Podman oder Docker installiert, funktioniert aber nicht, führt Agento keine Befehle aus, statt sie ungeschützt zu starten.

### Oberfläche

Die Oberfläche hat vier Ansichten, zwischen denen Tab wechselt: den Verlauf, die Änderungen als Diff, die Aufgaben und die Hilfe. Ist das Fenster mindestens 107 Spalten breit, steht neben dem Verlauf eine Übersicht mit den Aufgaben des geöffneten Agenten und den geänderten Dateien, bei mehreren Agenten auch mit deren Zustand. `/panel` blendet sie aus und wieder ein.

Die Statuszeile zeigt, was Agento gerade tut, das Modell, wie voll sein Kontextfenster ist und die Tasten, die im Moment zählen. Jede Farbe hat eine Bedeutung; die Hilfe führt sie auf.

<div align="center">
<img src="assets/welcome.png" alt="Der Startbildschirm von Agento mit Version, Projektordner und den ersten Tasten" width="900">
</div>

### Tasten und Befehle

| Taste | Wirkung |
|---|---|
| Enter | senden; ohne Text mit dem weitermachen, was unfertig ist |
| Strg+J | neue Zeile, unter Linux auch Alt+Enter, unter Windows Umschalt+Enter |
| Esc | Arbeit anhalten, sonst Eingabe leeren |
| Tab | Ansicht wechseln: Verlauf, Änderungen, Aufgaben, Hilfe |
| Alt+1 … 9 | Agent mit dieser Nummer öffnen |
| ↑ ↓, Bild↑ Bild↓ | blättern |
| Strg+P, Strg+N | frühere und spätere Eingaben, auch was noch wartet |
| Strg+O | alle Details: jeder Schritt, Diffs, Ausgaben, Gedanken des Modells |
| Strg+C | anhalten, sonst Eingabe leeren, sonst beenden (zweimal, solange andere Agenten arbeiten) |

Befehle brauchst du nur für Besonderes. Nach `/` stehen die zur Wahl, die gerade etwas bewirken; die Hilfe nennt alle.

| Befehl | Wirkung |
|---|---|
| `/new` | neues Gespräch; während der Agent arbeitet oder offene Änderungen hat, ein weiterer Agent |
| `/new <Aufgabe>` | ein weiterer Agent mit dieser Aufgabe |
| `/close` | einen ruhenden Agenten schließen |
| `/undo` | die letzte Aufgabe oder das letzte Ziel zurücknehmen; was unfertig ist, verwerfen |
| `/apply` | Änderungen einer unfertigen Aufgabe ins Projekt übernehmen |
| `/resume` | letztes Gespräch zurückholen |
| `/model` | Modell des Hauptservers wechseln; startet auch Modelle, die auf diesem Rechner liegen |
| `/server` | Hauptserver wechseln |
| `/steps`, `/tools` | Schrittlimit je Anlauf, Modus der Tool-Aufrufe (für alle Server; fragt die anderen neu) |
| `/network an`, `/network aus` | Netzwerk für Befehle im Container |
| `/container an`, `/container aus` | Befehle im Container oder mit deinen Rechten ausführen |
| `/panel` | die Übersicht neben dem Verlauf zeigen oder verbergen |
| `/save` | Server und Modelle in `agento.toml` sichern |
| `/export` | Verlauf in `.agento/verlauf.txt` sichern |
| `/quit` | beenden |

Für Skripte gibt es denselben Agenten ohne Oberfläche. Das Ergebnis steht auf der Standardausgabe, der Fortschritt auf der Fehlerausgabe. Mehrere Aufgaben bearbeiten [mehrere Agenten](#mehrere-agenten) gleichzeitig:

```sh
agento task "Schreibe einen Test für die Funktion parse"
```

### Der Planer

Ein Planer liest das Projekt, ohne etwas zu ändern, und macht aus deinem Ziel Aufgaben. In der Oberfläche bekommt er jede Eingabe zuerst, zusammen mit dem, was im Gespräch bisher geschah. Direkt an den Agenten gehen nur deine Antwort auf eine Frage von ihm, Eingaben, solange er offene Änderungen hat, und was du einem Agenten schreibst, solange das Ziel, an dem er mitarbeitet, offen ist. Der Umweg kostet meist einige Sekunden: Mit `Qwen4-35B-A3B` und `gpt-oss-20b` vergingen auf einer Grafikkarte mit 16 GB im Mittel 4 bis 11 Sekunden, bis der Agent zu schreiben begann. Bei `agento task` sind die Texte dahinter das Ziel.

- **Aufgaben:** Was ein Agent in einem Zug schafft, bleibt eine einzige Aufgabe, auch eine Frage. Ein großes Ziel wird zu mehreren: jede mit einer Prüfung, den Dateien, die sie ändert, und den Aufgaben, auf denen sie aufbaut. Aufgaben ohne Abhängigkeit laufen gleichzeitig, jede mit eigenem Agenten; eine spätere bekommt die Berichte derer, auf denen sie aufbaut.
- **Rückfragen:** Ist das Ziel unklar, stellt der Planer vorher bis zu drei Fragen, aber nur einmal. Was du offenlässt, entscheidet er selbst und nennt es in den Aufgaben. Deine Antworten bekommen die Agenten mit dem Ziel. Ein „vergiss es“ verwirft das Ziel.
- **Prüfer:** Sagt ein Agent, er sei fertig, und sind die Checks des Projekts grün, liest das Modell die Änderung als Prüfer noch einmal, bevor sie landet. Er kennt die Aufgabe und den Diff, nicht den Bericht des Agenten, und misst die Änderung an dem, was Agento gezählt hat (siehe Kennzahlen). Findet er Mängel, bekommt derselbe Agent sie zurück; das zählt als Anlauf. Hat der Agent dich etwas gefragt, wird seine Änderung genauso geprüft, weiter arbeitet er daran aber erst mit deiner Antwort. Kommt der Prüfer zu keinem Urteil, gilt die Änderung als angenommen, und Agento sagt das. `review = false` unter `[limits]` in der [Konfiguration](#konfiguration) schaltet ihn ab, für die Oberfläche wie für `agento task`.
- **Prüfung des Ziels:** Zu einem Plan aus mehreren Aufgaben schreibt der Planer, woran man das erreichte Ziel erkennt: bis zu fünf Befehle, etwa `cargo test` oder ein Aufruf des neuen Unterbefehls, und Kriterien, die er selbst durch Lesen prüft. Der Plan zeigt beides. Ist alles gelandet, führt Agento die Befehle in einer frischen Kopie des Projekts aus (ohne Arbeitskopie im Projekt selbst), und der Planer prüft mit den Ergebnissen das Projekt gegen das Ziel. Ein roter Befehl heißt: Das Ziel ist nicht erreicht, auch wenn der Planer nichts mehr offen sieht.
- **Was noch fehlt:** Sieht der Planer dabei eine Lücke oder ist nicht alles gelandet, plant er einmal nach, zum Beispiel kleinere Aufgaben. Danach meldet Agento, was offen ist. In der Oberfläche lässt Enter den Planer dann von dort aus weitermachen. Eine Aufgabe, die nicht landet, bleibt mit ihren Änderungen und dem Grund bei ihrem Agenten.
- **Kein Plan:** Liefert der Planer keinen brauchbaren Plan, läuft deine Eingabe als Aufgabe, so wie sie ist.

In der Oberfläche startet auch ein Plan aus mehreren Aufgaben sofort, weil Esc ihn anhält und `/undo` ihn zurücknimmt. Ohne Arbeitskopie startet er mit einer Warnung. `/plan` und `/go` aus älteren Versionen gehen noch, nötig sind sie nicht mehr.

**`agento task`** fragt dagegen, bevor ein Plan aus mehreren Aufgaben läuft:

- `--yes` startet ohne Freigabe und ohne Rückfragen des Planers.
- Ohne Terminal, etwa in einem Skript, fragt der Planer nichts, und der Plan bleibt im Aufgabengraphen stehen, bis `agento run` ihn ausführt.
- Eine einzelne Aufgabe startet sofort; hat der Planer nachgefragt, zeigt Agento sie vorher. Auf seine Fragen antwortest du je Frage in einer Zeile, eine leere überlässt ihm die Wahl.
- Ist das Ziel nicht erreicht oder konnte einer seiner Befehle gar nicht laufen, endet `agento task` mit einem Fehler.

### Konfiguration

Einstellungen für ein Projekt stehen in `agento.toml` im Projektverzeichnis, Einstellungen für alle Projekte in deiner eigenen Konfiguration (siehe oben). Das Projekt hat Vorrang. Ein Startbefehl ist in einem Projekt nicht erlaubt, damit ein fremdes Repository keine Programme starten kann.

```toml
[[endpoint]]
url = "http://localhost:8080/v1"
# model = "qwen4"       # Standard: das erste Modell, das der Server meldet
# context = 32768       # Kontext je Slot in Tokens, Standard: Angabe des Servers
# tools = "text"        # Standard: gemessen mit agento probe, sonst native
# slots = 2             # gleichzeitige Anfragen, Standard: Angabe des Servers, sonst gemessen

[exec]                  # optional; ein Projekt darf die Werte nur senken
# workers = 4           # Agenten gleichzeitig, Standard: doppelte Slotzahl, 2 bis 8
# heavy = 2             # Befehle gleichzeitig, Standard: nach Kernen und Speicher

# [checks]              # erst wenn sie gelingen, ist eine Aufgabe fertig; ohne diesen Abschnitt schlägt Agento welche vor
# build = "cargo build"
# test = "cargo test"

[protect]               # optional
# paths = ["docs/interfaces.md", "vendor/"]   # das darf kein Agent ändern

[limits]                # optional, hier die Standardwerte
steps = 100
shell_timeout = 120
output_chars = 8000
attempts = 3            # so viele Anläufe hat ein Agent für eine Aufgabe
review = true           # ein Prüfer liest jede Änderung, bevor sie landet; false schaltet ihn ab
```

- Standard ist `native`: Der Server liefert die Tool-Aufrufe. llama.cpp braucht dafür `--jinja`. `text` läuft mit jedem Server, brauchte mit Qwen 4 im Test aber zwei- bis dreimal so lange. Hat [`agento probe`](#messen) den Server gemessen, gilt der Modus, der dort funktioniert hat; nennt die Konfiguration ein Modell, der aus dessen Messung.
- Die Befehle unter `[checks]` ([Checks](#checks)) führt Agento aus, sobald der Agent eine Aufgabe mit Änderungen fertig meldet, `build` zuerst. Schlägt einer fehl, bekommt der Agent die Ausgabe und arbeitet weiter; nach drei solchen Anläufen scheitert die Aufgabe, und ihre Änderungen bleiben in der Kopie. Die Befehle laufen wie die des Agenten: im Container, ohne Container mit deinen Rechten. Prüfe sie deshalb in einem fremden Projekt, bevor du dort ohne Container arbeitest.
- Ist seit Beginn einer Aufgabe etwas anderes ins Projekt gekommen, etwa die Aufgabe eines anderen Agenten, laufen die Checks vor der Übernahme noch einmal: in der Kopie, auf ihren Änderungen zusammen mit dem neuen Stand. So lange warten andere Übernahmen, deshalb bekommen diese Checks den nächsten freien Platz für Befehle vor allen anderen; neue Aufgaben beginnen trotzdem. Ist ein Check dort rot, nimmt derselbe Agent die Aufgabe wieder auf; das zählt als Anlauf. Bleibt sie danach offen, macht in der Oberfläche Enter weiter, und `/apply` übernimmt sie ohne Checks.
- Am Ende von `agento task` steht, was Agento selbst gezählt hat: Dateien, Zeilen und was davon netto bleibt. Darunter stehen die Kennzahlen der Änderung, etwa `Code ohne Tests: 92 Zeilen mehr · Tests: 40 Zeilen mehr · neue Abhängigkeit: serde_yaml · Lockdateien: 9 Pakete mehr`, ebenso unter einer erledigten Aufgabe in der Oberfläche und bei `/apply`.
- **Kennzahlen:** Bei jeder Übernahme zählt Agento aus den geänderten Dateien vorher und nachher, was die Änderung am Umfang des Projekts ändert:
  - Codezeilen ohne Tests, Kommentare und Leerzeilen. Tests erkennt Agento an Ordnern wie `tests/` und Namen wie `x_test.go` oder `a.test.ts`, in Rust auch am `#[cfg(test)]`-Teil einer Datei.
  - Testzeilen, gezählt wie Code.
  - Direkte Abhängigkeiten, die das Projekt neu bekommt oder verliert, aus `Cargo.toml`, `package.json`, `go.mod`, `pyproject.toml` und Requirements-Dateien wie `requirements.txt` oder `requirements.in`. Eine, die schon ein anderes Manifest des Projekts nennt, ist nicht neu, und Pakete, die das Projekt selbst macht, sind keine Abhängigkeiten.
  - Pakete in Lockdateien (`Cargo.lock`, `package-lock.json`, `yarn.lock`, `poetry.lock`, `uv.lock`). Eine Requirements-Datei, die pip-compile oder `uv pip compile` erzeugt hat, zählt ebenso.

  Der Prüfer bekommt diese Zahlen als Tatsachen und beanstandet Wachstum, das die Aufgabe nicht braucht. Die Begründung dafür ist die Aufgabe selbst: Nennt sie eine neue Abhängigkeit, ist sie erlaubt. Die Zahlen allein lehnen nichts ab; ohne Prüfer zeigt Agento sie nur. Soll es gar keine neuen Abhängigkeiten geben, schütze die Manifeste mit `[protect]` oder schreibe es in die `AGENTO.md`.
- Was unter `[protect]` steht, lehnen die Datei-Werkzeuge des Agenten ab. Ändert ein Befehl eine solche Datei trotzdem, übernimmt Agento die Aufgabe nicht; ihre Änderungen bleiben in der Kopie, und `/apply` oder `/undo` entscheidet.
- Eine Datei `AGENTO.md` im Projekt enthält Regeln, die jeder Agent zu Beginn bekommt, etwa Konventionen oder was als eingefroren gilt.
- Erreicht eine Aufgabe das Schrittlimit, findet der Prüfer Mängel, oder hat sich das Projekt inzwischen an denselben Stellen geändert, nimmt derselbe Agent sie wieder auf, bis `attempts` Anläufe verbraucht sind. Erst danach bleibt sie offen, oder gleich, wenn er dich etwas gefragt hat.
- `agento doctor` prüft, was Agento auf dem Rechner vorfindet: Git, Shell, Schutz der Befehle, Modellserver mit Kontext und Slots, die Messung von `agento probe` samt Qualität je Rolle, Checks. Es startet dabei nichts und endet mit einem Fehler, wenn so keine Aufgabe laufen kann.
- `agento clean` löscht die Ordner von Agenten, die niemand benutzt und in denen keine offene Arbeit liegt, samt ihren Gesprächen. Erledigte Aufgaben lassen sich danach nicht mehr zurücknehmen. Projekte, deren Ordner es nicht mehr gibt, nennen `agento clean` und `agento doctor` nur, denn ob ein Laufwerk nur gerade fehlt, weißt nur du. `agento clean --gone` räumt statt des aktuellen Projekts ihre Ordner auf; was dabei bleibt, weil es offene Arbeit enthält, steht mit Pfad da, zum Löschen von Hand. Ordner aus der Zeit vor 0.8.5 nennen ihr Projekt erst, wenn es wieder geöffnet wird; die übrigen zählt `--gone` nur. Die Kennzahlen eines Projekts (`budgets.json`) bleiben bei `agento clean` erhalten und gehen mit `--gone`, wenn es das Projekt nicht mehr gibt.
- `agento status` zeigt die Aufgaben des Projekts und was aus ihnen wurde, darunter die Kennzahlen aller Übernahmen und Rücknahmen durch Agento zusammen. `agento run` bearbeitet die, die noch warten, etwa nach einem Abbruch mit Strg+C.
- `--steps <N>` überschreibt `limits.steps` für einen einzelnen Lauf, etwa `agento --steps 5`.
- Ohne Container führt Agento Befehle unter Linux mit `bash` aus, falls vorhanden, sonst mit `sh`; unter Windows mit der Bash aus Git for Windows, falls Git installiert ist, sonst mit `cmd`. Hilfsdateien des Agenten gehören in `$TMPDIR`, einen Ordner je Agent außerhalb des Projekts.

### Checks

Checks sind Befehle, die gelingen müssen, bevor eine Änderung in dein Projekt kommt. Ohne sie entscheidet nur der Prüfer, und der übersieht manchmal sogar Syntaxfehler. Fehlt der Abschnitt `[checks]`, schlägt die Oberfläche nach einer Übernahme passende vor:

| Im Projekt | Vorschlag |
|---|---|
| `Cargo.toml` | `cargo build --workspace`, `cargo test --workspace`; ohne Container nur, wenn `target` in der `.gitignore` steht |
| `go.mod` | `go vet ./...`, `go test ./...` |
| `package.json` mit einem Testskript, das von selbst endet | `npm test`; braucht das Projekt Pakete, nur mit `node_modules` in der Arbeitskopie |
| sonst, wenn die Änderung Python enthält | Syntaxprüfung aller Dateien mit `compileall`, dazu die Tests mit `pytest` oder `unittest`, falls es welche gibt |

- **Enter oder „ja“:** Agento probiert die Befehle sofort in einer frischen Kopie aus. Was grün ist, steht danach in `agento.toml` und läuft ab der nächsten Aufgabe. Was rot ist, trägt es nicht ein, weil sonst jede Aufgabe daran scheitern würde: Schreib „behebe das“, und nach der nächsten Übernahme fragt Agento noch einmal. Eingaben warten so lange; Esc bricht das Ausprobieren ab, dann fragt Agento erst nach dem nächsten Start wieder.
- **„nein“:** Agento fragt in diesem Projekt nicht mehr. Ein leerer Abschnitt `[checks]` sagt dasselbe für alle, die am Projekt arbeiten.
- **Alles andere** ist wie immer deine nächste Aufgabe, und Agento fragt erst nach dem nächsten Start wieder.

Fehlte einem Befehl nur das Internet, erlaubt es `/network an`, danach probiert Enter es noch einmal. Andere Sprachen und eigene Befehle trägst du selbst in `agento.toml` ein; was du dort änderst, gilt ab dem nächsten Start. Im Container hat jeder Agent eigene Pakete: Braucht ein Check welche, die nicht im Image stecken, nimm ein eigenes Image ([Container](#container)). Ohne Arbeitskopie und bei `agento task` schlägt Agento nichts vor, eingetragene Checks laufen aber auch dort.

### Messen

```sh
agento probe
```

misst in ein bis zwei Minuten den Modellserver, den Agento benutzen würde, mit dem Modell, das er gerade bereithält:

```
ok  Modellserver   http://127.0.0.1:8080/v1
ok  Modell         Qwen4-30B-A3B-Q4_K_M, Kontext 32768 je Slot
ok  Tool-Aufrufe   native: 3 von 3 Probeaufrufen gültig
ok  Tempo          erstes Token nach 0,40 s bei 2264 Tokens Prompt (5660 Tokens/s gelesen), danach 61 Tokens/s geschrieben
ok  Gleichzeitig   1: 61 · 2: 112 Tokens/s zusammen
ok  Slots          2 laut Server.
```

- **Tool-Aufrufe:** Das Modell soll dreimal ein bestimmtes Tool aufrufen, erst als Tool-Aufruf des Servers (`native`), und wenn das nicht reicht, als Text (`text`). Native bleibt, solange es mindestens zwei von drei schafft oder Text nicht mehr schafft.
- **Tempo:** wie schnell das Modell einen Prompt aus Fülltext liest, ein Viertel seines Kontexts und höchstens gut 2000 Wörter, und danach schreibt, allein auf dem Server. Jede Anfrage beginnt anders, damit kein Cache die Zahlen schönt.
- **Gleichzeitig:** 1, 2, 4 und 8 Anfragen gleichzeitig, jeweils dreimal, bis der Durchsatz nicht mehr deutlich steigt. Nennt der Server seine Slots, misst Agento nur bis dahin; sonst ist das Ergebnis die Zahl der Slots.

Das Ergebnis steht in `probe.json` im Datenordner von Agento, je Adresse und Modell. Ab dem nächsten Start gilt daraus:

- der Tool-Modus, wenn die Konfiguration keinen nennt: der aus der Messung des Modells, das die Konfiguration nennt. Nennt sie keins, der der neuesten Messung an der Adresse; passt die nicht zum Modell, das der Server bereithält, sagt Agento das beim Start. Er steht vor dem Verbinden fest und gilt, bis `/model` oder `/server` den Hauptserver wechselt; ein Gespräch, das anders aufgezeichnet ist, geht dann an einen Server in seinem Modus oder beginnt neu.
- die Slots aus der Messung des Modells, das der Server dann bereithält, wenn weder die Konfiguration noch der Server welche nennen. Gibt es für dieses Modell keine Messung, sagt Agento das beim Start.

In `agento.toml` schreibt die Messung nichts, auch `/save` nicht. `agento doctor` zeigt, wie alt sie ist.

- Läuft kein Server, startet `agento probe` ihn so, wie `agento task` es täte, und beendet ihn danach wieder.
- Arbeitet llama.cpp gerade für jemand anderen, etwa für Agenten in einem anderen Fenster, wartet die Messung bis zu 30 Sekunden und bricht dann ab, ohne etwas zu speichern. Daneben gemessen wären die Zahlen falsch.
- Ruft das Modell Tools in keinem Modus zuverlässig auf, endet `agento probe` mit einem Fehler; gespeichert wird die Messung trotzdem.
- `--url` und `--model` wählen einen anderen Server oder ein anderes Modell.
- [Mehrere Server](#mehrere-modellserver) misst es nacheinander. Scheitert die Messung an einem, misst es die anderen trotzdem und endet danach mit einem Fehler.

#### Wie gut das Modell arbeitet

```sh
agento probe --quality
```

misst und speichert zuerst wie oben. Danach bearbeitet das Modell kleine Aufgaben in einem Beispielprojekt, das Agento mitbringt, mit denselben Prompts und Tools wie im echten Betrieb:

```
ok  Umsetzen       4 von 4 Aufgaben gelöst, im Mittel 6 Schritte
--  Planen         6 von 8 Zielen richtig geplant
--  Planen         `chain`: 0 von 2, README.md beginnt zu früh
--  Prüfen         5 von 8 Paaren richtig: 7 von 8 fehlerhaften Änderungen abgelehnt, 2 von 8 guten beanstandet
--  Prüfen         `usage`: 1 von 2, den Fehler nicht gefunden
--  Prüfen         `package`: 0 von 2, zu Unrecht beanstandet: …
```

- **Umsetzen:** Regeln ergänzen, einen roten Check reparieren, eine Funktion überall umbenennen und zugeben, dass eine Aufgabe an einer geschützten Datei scheitert.
- **Planen:** zwei Ziele, für die eine Aufgabe reicht, und zwei, die in drei gehören. Agento prüft, ob die Aufgaben sagen, was verlangt war, und ob sie gleichzeitig oder nacheinander beginnen, wie es das Ziel verlangt.
- **Prüfen:** vier Paare aus einer fehlerhaften und einer guten Änderung. Ein Paar zählt nur, wenn das Modell die fehlerhafte ablehnt und die gute annimmt.

Was herauskommt, bewertet Agento selbst, ohne ein Modell zu fragen. Befehle des Modells laufen dabei nicht auf deinem Rechner: Das Beispielprojekt liegt in einem Ordner für temporäre Dateien, und seinen einzigen Befehl beantwortet Agento. Container, Python oder Git Bash braucht es dafür nicht.

Bei 60 Tokens/s dauert das etwa 5 bis 10 Minuten; Agento nennt vorher die Zeit für dein Modell. Sind in der ersten Runde zwei oder drei von vier richtig, folgt für diese Rolle eine zweite, außer die erste dauerte viel länger als geschätzt. Jede fertige Rolle wird sofort gespeichert, Strg+C verliert also nur die laufende. Eine spätere Messung ohne `--quality` lässt die Ergebnisse stehen, `agento doctor` zeigt sie.

Agento wählt danach noch kein Modell. Das Ergebnis zeigt, ob ein Modell einer Rolle grob gewachsen ist; für eine Rangfolge ähnlich guter Modelle sind es zu wenige Proben.

## Lizenz

Die Programme in den [Releases](https://github.com/MD220411/Agento/releases) stehen unter der [Apache-Lizenz 2.0](https://github.com/MD220411/Agento/blob/main/LICENSE). Sie enthalten Bibliotheken anderer, die unter ihren eigenen Lizenzen stehen; deren Texte stehen in [THIRD-PARTY-LICENSES.md](https://github.com/MD220411/Agento/blob/main/THIRD-PARTY-LICENSES.md), auch bei jedem Release.
