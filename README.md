# Agento

Harness für KI-Agenten, die mit lokalen Modellen Software entwickeln. Der Gesamtplan steht in [PLAN.md](PLAN.md).

Stand: Phase 1. Ein einzelner Agent bearbeitet eine Aufgabe. Parallele Agenten, Planung und Container folgen.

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
agento task "Schreibe einen Test für die Funktion parse" --url http://localhost:8080/v1
```

Dauerhaft in `agento.toml` im Projektverzeichnis:

```toml
[[endpoint]]
url = "http://localhost:8080/v1"
context = 32768         # Kontext je Slot in Tokens, Standard 16384
tools = "text"          # oder "native", wenn der Server tool_calls liefert

[limits]                # optional, hier die Standardwerte
steps = 40
shell_timeout = 120
output_chars = 8000
```

- `text` funktioniert mit jedem Server. `native` braucht bei llama.cpp den Start mit `--jinja`.
- `context` muss zum Server passen: Bei llama.cpp teilt sich der Wert von `-c` in der Regel auf die Slots (`-np`) auf.

## Entwicklung

```sh
cargo test
cargo clippy --all-targets -- -D warnings
```

Eine Version entsteht durch Anheben von `version` in `Cargo.toml` und einen passenden Tag, etwa `v0.1.1`.
