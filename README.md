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

Im Projektverzeichnis, mit laufendem llama.cpp-Server (oder einem anderen Server mit OpenAI-kompatibler Schnittstelle):

```sh
agento                                        # Server unter http://localhost:8080/v1
agento --url http://192.168.0.20:8080/v1      # anderer Server
```

Das öffnet die Oberfläche. Dort eine Aufgabe oder Frage eintippen und mit Enter senden. Weitere Eingaben reihen sich ein, solange der Agent arbeitet.

| Taste | Wirkung |
|---|---|
| Enter / Alt+Enter | senden / neue Zeile |
| Esc | laufende Arbeit abbrechen |
| Tab | Ansicht wechseln: Verlauf, Änderungen, Aufgaben, Hilfe |
| ↑ ↓, Bild↑ Bild↓ | blättern |
| Strg+P, Strg+N | frühere und spätere Eingaben |
| Strg+O | alle Details: Ausgaben, Gedanken des Modells |
| Strg+C | abbrechen, Eingabe leeren, beenden |

| Befehl | Wirkung |
|---|---|
| `/new` | neues Gespräch: Verlauf, Kontext und Warteschlange leeren |
| `/undo` | Änderungen der letzten Aufgabe zurücknehmen, soweit sie mit `write` und `edit` entstanden |
| `/model`, `/server` | Modell oder Modellserver wechseln |
| `/steps`, `/tools` | Schrittlimit, Modus der Tool-Aufrufe |
| `/save` | Server und Modell in `agento.toml` sichern |
| `/export` | Verlauf in `.agento/verlauf.txt` sichern |
| `/quit` | beenden |

Für Skripte gibt es denselben Agenten ohne Oberfläche. Das Ergebnis steht auf der Standardausgabe, der Fortschritt auf der Fehlerausgabe:

```sh
agento task "Schreibe einen Test für die Funktion parse"
```

Dauerhaft in `agento.toml` im Projektverzeichnis:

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

Eine Version entsteht durch Anheben von `version` in `Cargo.toml` und einen passenden Tag, etwa `v0.2.0`.
