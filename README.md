# Agento

Harness für KI-Agenten, die mit lokalen Modellen Software entwickeln. Der Gesamtplan steht in [PLAN.md](PLAN.md).

Stand: Phase 1. Ein einzelner Agent bearbeitet Aufgaben nacheinander. Parallele Agenten, Planung und Container folgen.

> **Achtung:** In Phase 1 laufen Shell-Befehle des Agenten ohne Container, direkt mit den Rechten deines Benutzers. Nutze ein Testrepo, dessen Stand in Git gesichert ist.

## Installation (Linux, x86_64)

```sh
mkdir -p ~/.local/bin
curl -fL -o ~/.local/bin/agento https://github.com/MD220411/Agento/releases/latest/download/agento-x86_64-unknown-linux-musl
chmod +x ~/.local/bin/agento
```

`~/.local/bin` muss im `PATH` liegen. Die Windows-Version liegt unter [Releases](https://github.com/MD220411/Agento/releases).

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

Das öffnet die Oberfläche und startet llama.cpp, falls es noch nicht läuft. Dort eine Aufgabe oder Frage eintippen und mit Enter senden. Das geht schon, während das Modell lädt. Weitere Eingaben reihen sich ein, solange der Agent arbeitet.

Ist eine Aufgabe fertig, bleiben im Verlauf die Frage, die Antwort und die geänderten Dateien stehen. Strg+O zeigt jeden Schritt, die Ansicht „Änderungen“ die Diffs.

### Start von llama.cpp

1. Läuft schon ein Server, benutzt Agento ihn. Ohne eingestellte Adresse sucht es auf Port 8080 und 9931, den Standardports von llama.cpp.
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

Ein Server auf einem anderen Rechner oder mit anderer Software (OpenAI-kompatible Schnittstelle) braucht nur die Adresse:

```sh
agento --url http://192.168.0.20:8080/v1
```

### Tasten und Befehle

| Taste | Wirkung |
|---|---|
| Enter / Alt+Enter | senden / neue Zeile |
| Esc | laufende Arbeit abbrechen |
| Tab | Ansicht wechseln: Verlauf, Änderungen, Aufgaben, Hilfe |
| ↑ ↓, Bild↑ Bild↓ | blättern |
| Strg+P, Strg+N | frühere und spätere Eingaben |
| Strg+O | alle Details: jeder Schritt, Diffs, Ausgaben, Gedanken des Modells |
| Strg+C | abbrechen, Eingabe leeren, beenden |

| Befehl | Wirkung |
|---|---|
| `/new` | neues Gespräch: Verlauf, Kontext und Warteschlange leeren |
| `/undo` | Änderungen der letzten Aufgabe zurücknehmen, soweit sie mit `write` und `edit` entstanden |
| `/model` | Modell wechseln; startet auch Modelle, die auf diesem Rechner liegen |
| `/server` | Modellserver wechseln |
| `/steps`, `/tools` | Schrittlimit, Modus der Tool-Aufrufe |
| `/save` | Server und Modell in `agento.toml` sichern |
| `/export` | Verlauf in `.agento/verlauf.txt` sichern |
| `/quit` | beenden |

Für Skripte gibt es denselben Agenten ohne Oberfläche. Das Ergebnis steht auf der Standardausgabe, der Fortschritt auf der Fehlerausgabe:

```sh
agento task "Schreibe einen Test für die Funktion parse"
```

### Konfiguration

Einstellungen für ein Projekt stehen in `agento.toml` im Projektverzeichnis, Einstellungen für alle Projekte in deiner eigenen Konfiguration (siehe oben). Das Projekt hat Vorrang. Ein Startbefehl ist in einem Projekt nicht erlaubt, damit ein fremdes Repository keine Programme starten kann.

```toml
[[endpoint]]
url = "http://localhost:8080/v1"
# model = "qwen4"       # Standard: das erste Modell, das der Server meldet
# context = 32768       # Kontext je Slot in Tokens, Standard: Angabe des Servers
# tools = "text"        # nur nötig, wenn der Server keine Tool-Aufrufe unterstützt

[limits]                # optional, hier die Standardwerte
steps = 40
shell_timeout = 120
output_chars = 8000
```

- Standard ist `native`: Der Server liefert die Tool-Aufrufe. llama.cpp braucht dafür `--jinja`. `text` läuft mit jedem Server, brauchte mit Qwen 4 im Test aber zwei- bis dreimal so lange.
- `--steps <N>` überschreibt `limits.steps` für einen einzelnen Lauf, etwa `agento --steps 5`.
- Unter Windows führt Agento Befehle mit der Bash aus Git for Windows aus, falls Git installiert ist, sonst mit `cmd`.

## Entwicklung

```sh
cargo test
cargo clippy --all-targets -- -D warnings
```

Eine Version entsteht durch Anheben von `version` in `Cargo.toml` und einen passenden Tag, etwa `v0.3.0`.
