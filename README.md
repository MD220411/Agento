<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/logo-dark.svg">
  <img src="assets/logo-light.svg" alt="Agento" width="300">
</picture>

### Builds large projects with local models

You describe a project. Agento plans it, splits it into tasks, has several agents work on it and checks everything.<br>
The models run on your computer.

[![Release](https://img.shields.io/github/v/release/MD220411/Agento?label=Release&color=3d73b3)](https://github.com/MD220411/Agento/releases/latest)
![Platforms](https://img.shields.io/badge/Platforms-Linux%20%C2%B7%20Windows-555555)

[The path](#the-path-of-an-order) · [Installation](#installation) · [Usage](#usage) · [Interface](#interface) · [Keys and commands](#keys-and-commands) · [Working copy](#working-copy) · [Model servers](#several-model-servers) · [Containers](#containers) · [Checks](#checks) · [Configuration](#configuration) · [License](#license)

</div>

<br>

<div align="center">
<img src="assets/screenshot.png" alt="The flow in Agento's interface: input, planner and split are done, two agents are working, one task is being checked, one is just going into the merged project" width="900">
<br>
<sub>The interface at work, with sample data</sub>
</div>

<br>

<table>
<tr><td><b>For large projects</b></td><td>

Every order gets an overall plan, its own tasks with task plans, a team of agents and two checks. For a short chat or one line of code that is too much effort.

</td></tr>
<tr><td><b>Local</b></td><td>

Works with llama.cpp or any server with an OpenAI-compatible API.

</td></tr>
<tr><td><b>No setup</b></td><td>

Finds `llama-server` and GGUF models, starts the server itself and stops it again.

</td></tr>
<tr><td><b>Parallel</b></td><td>

Up to eight agents work at the same time, each on one task and in its own copy. How many there are depends on the model servers.

</td></tr>
<tr><td><b>Checked</b></td><td>

A reviewer looks at every task, testers at the whole project at the end. What they find is reworked.

</td></tr>
<tr><td><b>Visible</b></td><td>

The interface in the terminal shows the flow as a diagram: who is working on what right now, what is being checked and what is already in place.

</td></tr>
<tr><td><b>Sandboxed</b></td><td>

The agents' commands run in containers with Podman or Docker that see only the project and have no network.

</td></tr>
<tr><td><b>Undoable</b></td><td>

Your project changes only when everything is checked. `/undo` undoes the whole order.

</td></tr>
<tr><td><b>One program</b></td><td>

A single file for Linux and Windows that updates itself. For scripts: `agento task "…"`.

</td></tr>
</table>

## The path of an order

Every input takes the same path:

```mermaid
flowchart TD
    U([Your input]) --> P[Planner]
    P -- overall plan --> S[Split into tasks,<br>each with its task plan]
    S -- tasks --> A[Agents<br>as many as the model servers can handle]
    S -- task plan --> T
    A -- finished task --> T[Review and test]
    T -- defects --> A
    T -- all right --> J[Merge into one project]
    J -- merged project --> W[Final check]
    P -- overall plan --> W
    W -- new tasks --> A
    W --> E([Result in your project])
```

1. **Planner:** It reads your project without changing anything and writes the overall plan: what is to be built, from which parts, in which files, and what the parts share. If your order can be understood in different ways, it asks first, at most twice with up to three questions.
2. **Split:** The overall plan becomes tasks: first a shared base, then parts that need nothing but that base. Each task has its task plan, a check, the files it changes and the tasks it builds on. Added to these are commands that check the finished whole.
3. **Agents:** Each agent works on one task, in its own copy. Tasks that do not build on each other and change different files run at the same time. Each agent knows which parts the others are building and leaves their files alone. If an agent is stuck, another one takes over what it already has.
4. **Review and test:** The [checks](#checks) run first. If they are green, a reviewer reads the change and compares it with the task plan. Defects go back to the same agent until everything is right or its three attempts are used up.
5. **Merge:** Finished tasks go one at a time into the merged project, a copy next to your project. If something does not fit together there, the agent that came later resolves it.
6. **Final check:** Agento runs the commands from the overall plan in a fresh copy. In addition, testers that do not know the project write test cases from your order, sentence by sentence: for every command, every rule and every error case you name. Agento runs them and compares the results itself. If something differs, other testers work out independently what is right; what two of them agree on counts as a defect. Defects become new tasks. When an agent reports one of them done, Agento runs its test cases again at once, along with those that earlier fixes have already resolved: if the new fix undoes one of those, the agent reworks it, and if that does not help, the fix does not go in. At the end, all of them run once more. A defect gets one fix: if its task ended done and its test case still fails as before, no second task is planned. When only such test cases are left, the result goes into your project and names them under `Not proven:`. Testers go through your order once: after a check in which every test case that counts passes, the result is delivered.
7. **Result:** Only now does everything go into your project, with a report on what was built and how you use it. Above the report is what Agento has counted itself, so nobody has to take a model's word for it:

   ```
   Test cases: 205 passed (24 confirmed by a cross-checker); set aside: 12 dropped, 7 doubted; 4 rewritten by cross-checkers. Testers went through the order once.
   Not proven: 1 task landed without a reviewer's consent: "Import".
   Not covered: no other testers looked after the first ones found defects.
   ```

   - **Test cases:** how many the merged project passes, and how many of those were defects that a cross-checker confirmed and a fix resolved. Cross-checkers are the other testers of step 6, who work out what is right. Then how many still fail, and how many have not run since the order or your project changed. Set aside are the test cases that failed without being a defect: a cross-checker expected what the project does (dropped), or nobody agreed or answered (doubted). A dropped test case does not run again. A doubted one gets no fix, but runs again at every final check and counts again as soon as it passes; it does not decide the exit code. Rewritten are those that now expect what the cross-checkers worked out instead of what their tester wrote. A test case that expects nothing is not counted. The last sentence says how often testers went through the whole order; it is left out while a part of the order is open that no tester went through.
   - **Not proven:** what stands between the result and a proof: test cases that fail (those whose one fix changed nothing, and those of a result applied with `/apply`) or did not run, a result applied with `/apply` (the counts are then those of the last check), a project without a copy, where no test case can run, no test case that passed, a part of the order that no tester went through, and a task whose change went in without a reviewer's consent. If your project changes while the order runs, the test cases run on both together before the result goes in, and one that fails then is a defect like any other. Until they have run, `agento status` says that the test cases have not run since your project changed.
   - **Not covered:** what no test case shows and nobody looked at: test cases that expect nothing, that no other testers looked after the first ones found defects (where one pass finds something, another often finds more), parts of the order without a test case that counts, because the testers wrote none for them or all of theirs were set aside, scripts of testers that Agento could not use as written, tasks that failed or were left out and did not go in, and a review that is switched off. It does not count against the result.
   - The counts and the frame are Agento's own. The titles in quotes come from the testers and the planner.

> [!WARNING]
> Without [Podman, Docker or, on Linux, Bubblewrap](#containers), the agents' commands run with the permissions of your user account. They start in their [working copy](#working-copy) but can reach everything on the computer. In that case, save your state in Git first.

## Installation

Agento needs a model: [llama.cpp](https://github.com/ggml-org/llama.cpp) with a GGUF model on this computer, or a reachable server with an OpenAI-compatible API. It also needs [Git](https://git-scm.com), version 2.26 or later: without Git there is no working copy, which means only one agent at a time and no `/undo`. With [Podman or Docker](#containers), the agents' commands run sandboxed.

**Linux (x86_64)**

```sh
mkdir -p ~/.local/bin
curl -fL -o ~/.local/bin/agento https://github.com/MD220411/Agento/releases/latest/download/agento-x86_64-unknown-linux-musl
chmod +x ~/.local/bin/agento
```

`~/.local/bin` must be in your `PATH`.

**Windows (x86_64)**, in PowerShell:

```powershell
$dir = "$env:LOCALAPPDATA\Programs\agento"
New-Item -ItemType Directory -Force $dir | Out-Null
Invoke-WebRequest https://github.com/MD220411/Agento/releases/latest/download/agento-x86_64-pc-windows-msvc.exe -OutFile "$dir\agento.exe"
```

The folder must be in your `PATH`. All versions from 0.9.2 on are listed under [Releases](https://github.com/MD220411/Agento/releases).

To update:

```sh
agento update           # install the latest version
agento update --check   # only check for one
```

## Usage

In the project directory:

```sh
agento
```

This opens the interface and starts llama.cpp if it is not running yet. If you start `agento` in your home folder instead of a project, it offers the projects it last worked in; the number of a project opens it. Describe there what you want built and send it with Enter. This works even while the model is still loading. Agento does everything else on its own.

The more precise your order, the better the result: say what the program should be able to do, what it is built with and what already exists. Ctrl+J starts a new line, and pasted text may be long.

This is how you step in:

- **Answer:** If the planner asks something, your next input is the answer. Enter without text leaves the decision to it.
- **Add:** What you write during the work belongs to the order. It applies to all tasks that begin after that and to the final check.
- **Pause:** Esc pauses all agents.
- **Continue:** Enter without text continues from there, also after an error or a restart.
- **Undo:** `/undo` discards an open order or takes the last finished one out of the project again. Pause running work with Esc first.
- **Apply anyway:** `/apply` brings a paused order into the project as it is right now: without the open tasks and without the final check. The result then says what is not proven.

There is one order per project at a time. When it is done, your next input begins a new one; the planner knows what the last five produced.

### How llama.cpp starts

1. If a server is already running, Agento uses it. With no address configured, it looks on ports 8080 and 9931, the default ports of llama.cpp, and then wherever a running `llama-server` listens according to its start command.
2. Otherwise it runs the start command it remembers.
3. If it knows none, it searches for `llama-server` and GGUF models in the usual places. A single model starts right away; with several, you choose, and the list shows size and folder. If it finds nothing, it says whether `llama-server` or a model is missing, and `/search` searches again without a restart.

**Is llama.cpp already set up?** Start it once as usual and then open `agento`. Agento takes over the program, parameters, working directory and llama.cpp environment variables and starts the server the same way from then on.

On closing, Agento stops only the server it started itself. The start command is in your own configuration, `~/.config/agento/agento.toml` or on Windows `%APPDATA%\agento\agento.toml`:

```toml
[[endpoint]]
url = "http://127.0.0.1:8080/v1"
start = ["llama-server", "-m", "/models/qwen4.gguf", "--port", "8080", "--jinja"]
```

Agento never overwrites a remembered command on its own. To change it, edit the file, delete `start`, or start a model with `/model` in the interface and keep it with `/model keep` once it is loaded. If the file lists another server first, `/model keep` writes nothing: the first one is the main server at every start. Next to the file is `server.log` with the output of the last start.

If the server stops answering, the agent waits up to 15 minutes for it and then repeats the same step; a server that Agento started itself is restarted in the process. If the server reports an error (5xx) or cuts an answer short, for example because it cannot read a tool call of the model, the agent tries up to five times. If the server rejects a request after that or right away, the agent shortens the conversation and asks again, because often it was too long. If an answer came without a readable tool call, the agent demands one from the server the next time (`tool_choice`); if the server rejects that, it goes on without this requirement.

A server on another computer or running other software (OpenAI-compatible API) needs only the address:

```sh
agento --url http://192.168.0.20:8080/v1
```

### How much context Agento needs

What counts is the context per slot, which for llama.cpp is `-c` divided by `-np`.

| Context per slot | What it is enough for |
|---|---|
| 8k | small, clearly bounded tasks in a few files; tight for the overall plan of a large project |
| 16k | the same with some room to spare; strong models manage larger tasks but need many steps |
| **32k** | **recommended:** also tasks that have to read more than fits into the context at once |
| 64k and more | many files at once; this helps weaker models most |

The order may be much larger than the context, because every agent works only on its task. In addition it gets your order verbatim and the overall plan, both shortened if they fill more than about a sixth of the context. When the context gets tight during a task, Agento first removes old tool outputs, then old work steps; the task itself stays. Whatever the model needs again after that, it has to read anew; Agento tells it which files it has already written. A single answer may fill at most a quarter of the context, or half for the planner and the final check. If a model goes around in circles while thinking, Agento ends that after an eighth of the context on llama.cpp, or earlier with `--reasoning-budget` in the start command. This is why large tasks take longer with little context, and weaker models are more likely to miss something.

Measured with `gpt-oss-20b` and `Qwen4-35B-A3B` on a project of 3,000 lines, about 30,000 tokens, in which ten bugs were to be found: with 32k, `Qwen4-35B-A3B` fixed all ten and `gpt-oss-20b` four to six; with 8k it was five and at most two.

### Working copy

The agents do not work in your project. First a copy of it is made, the merged project, and each agent in turn gets its own copy of that. You can keep working in the meantime.

- **Done:** After the final check, all changes go into your project at once, uncommitted, as if made by hand. If you changed the same file in a different place, both are kept; Agento then checks the whole once more together with your changes: the commands and the test cases run again, and a test case that fails now is fixed before the result goes in.
- **Same place changed:** Your project stays as it is, and an agent merges the two versions. After that it is checked again.
- **Paused or stuck:** Your project stays as it is. Enter continues the work, `/apply` applies the state so far, `/undo` discards it.

Everything is on disk: overall plan, tasks, copies and the agents' conversations. If something was unfinished when Agento quit, Enter continues from there at the next start. Your project gets the result entirely or not at all: if the delivery fails, for example because another program has locked a file, Agento takes back what was already written.

Ignored folders such as `node_modules` or `build` are not part of the result: what an agent creates there stays in its copy. On Linux the agent gets existing package folders along with its copy; on Windows it has to install them again. Ignored single files up to 1 MB, such as `.env`, are included in the copy.

The copy exists without a container too: it keeps the agents' work apart, while the container protects the computer from their commands. Agento works without a copy, that is, directly in the project, when there is no Git, when the project contains submodules or further repositories, and from 50,000 files or 1 GB. It says so at startup. Then one task runs after the other, and every change is in the project immediately. Here too the order continues after a restart; `/undo` cannot undo changes, and there is no reviewer for single tasks. No test case can run either, so the result always counts as not proven.

The data is under `~/.local/share/agento`, on Windows in `%LOCALAPPDATA%\agento`. You can delete it at any time as long as Agento is not running; open orders are lost when you do.

### How many agents work

Agento asks llama.cpp for its slots and lets twice as many agents work, at least 2 and at most 8; with [several servers](#several-model-servers) all slots count together. `-np` in the start command gives more slots, for example `-np 2`; each slot then gets its share of `-c`. A server that names no slots, such as vLLM, gets one request after the other until [`agento probe`](#measuring) has measured how many at once are worthwhile.

Commands such as builds and tests wait in a shared queue so that several agents do not overload the computer. The number of places depends on the cores and memory of Podman or Docker.

Only one Agento works on a project at a time; a second window in the same folder does not open. Different projects can run at the same time, but each window counts the slots for itself.

### Without the interface

```sh
agento task "Build a CLI in Python that writes invoices from a CSV file as PDFs"
agento task "$(cat order.md)"
```

`agento task` takes the same path as the interface. Progress goes to standard error, each line with the number of its task. What Agento has counted and the report at the end go to standard output. The exit code is

- 0 when the result is in the project and nothing is left unproven,
- 2 when the result is in the project, but the line `Not proven:` names something,
- 1 when the result is not in the project: the order is stuck or was canceled, Agento could not start, or the arguments are wrong.

- The planner asks in the terminal when something is unclear: one line per question, an empty one leaves the choice to it. With `--yes` or without a terminal it decides itself.
- If an order is still open, the text adds to it. `agento run` continues it without text, for example after Ctrl+C.
- `agento status` shows the order, its tasks and what became of them, with the same lines as at the end. For an open order they stand under `So far:` as soon as its test cases have run.

### Several model servers

If the configuration lists several servers, they work together, in the interface as well as with `agento task` and `agento run`:

```toml
[[endpoint]]
url = "http://127.0.0.1:8080/v1"      # this computer, llama.cpp

[[endpoint]]
url = "http://192.168.0.20:8000/v1"   # a second computer, for example with vLLM
```

- The servers of the project apply, otherwise those of your own configuration. `--url` selects a single one, with whatever the configuration says about it.
- The first is the main server: it is the only one Agento searches for or starts itself, and the planner, the reviewer and the testers work on it. The others must already be running. Work begins as soon as each one has answered or dropped out. A server that does not answer stays out for this run; in the interface, `/tools` asks it again and sets the tool mode of all servers while doing so.
- Every task gets a server and stays with it, across its attempts too: that server has the start of its conversation in the cache. A new task goes to the first server in the list with a free slot; if all are busy, to the one with the fewest agents per slot.
- Tool mode, context and slots apply per server. `--tools` applies to all, `--model` and `--context` to the first.
- If a server fails during the work, its agents wait for it, as with a single server. New tasks go to the others until it answers again.
- `/model` and `/server` switch the main server, `/save` writes all servers to the configuration. `/model keep` stores the model of the main server in your own configuration.
- `agento doctor` checks every server, `agento probe` measures them one after the other.

### Containers

If Podman or Docker is installed, Agento runs each agent's commands in a container of its own. In there:

- Only the working copy of the project is visible, under `/work`. Your other files, environment variables and programs do not exist there.
- The network is off. `/network on` turns it on, for example to download packages. Agento remembers this for the project until `/network off` closes it again; the note is kept with Agento's data, not in the project. If a command lacks the internet, Agento points it out.
- `.git` is read-only, because Git later runs programs stored there outside the container. That is why you have to commit yourself.
- Packages, caches and build results are kept per project in a volume of their own, not in the project folder, and they persist.

The container starts in the background and ends with Agento, even if Agento crashes. The first time, Agento pulls the matching image (300 to 600 MB): `rust`, `golang` or `node`, depending on the project, otherwise `python`. For a new project the planned files decide. The image also contains Git, a C compiler and `make`.

**Set up Podman:**

```sh
sudo apt install podman            # Debian, Ubuntu; otherwise with your system's package manager

winget install RedHat.Podman       # Windows
podman machine init                # Windows, once: sets up a Linux environment in WSL
```

On Windows, Agento starts the Linux environment when needed and stops it again afterwards. To free disk space, use `podman volume prune -a` (caches of the projects) and `podman image prune -a` (images).

**Settings:**

```toml
[sandbox]
image = "docker.io/library/rust:slim"   # also in the project's agento.toml
network = true                          # only in your own configuration
runtime = "docker"                      # only in your own: "podman", "docker", "bwrap" or "none"
```

**Without Podman and Docker**, Agento sandboxes commands on Linux with Bubblewrap (`bwrap`) if it is installed: they see the programs and files of the computer but write only to the agent's work folder and to `$TMPDIR`, have no network and cannot get at `~/.ssh`, `~/.gnupg`, cloud credentials and variables holding tokens. This protects less than a container, which shows only the project: your other files stay readable. The status line then says `bwrap`. `runtime = "bwrap"` demands this level and aborts if it is not available.

For a single run there are `--network` and `--no-container`, in the interface `/network` (remembered for the project) and `/container`; during the work they take effect as soon as you pause and continue. If Podman or Docker is installed but does not work, Agento runs no commands rather than starting them unprotected.

### Interface

The **Flow** view shows the path of your order as a diagram. Every stage says what is happening there right now: what the planner is reading, which agent is working on what and for how long, which task is with the reviewer, how many are already merged and what the final check has measured. Yellow marks where work is going on, green what is done, gray what is still waiting. Below the diagram are the latest messages.

↑ and ↓ select a stage or an agent, Enter opens it and shows its work step by step, Esc goes back. Tab switches to the other views:

- **Overall plan:** the document everyone works from, with your additions and the checks of the whole.
- **Tasks:** every task with its state, task plan, defects found and result.
- **Changes:** what the order has changed in the merged project so far, or without an open order the changes in your project, as a diff.
- **Log:** orders, questions, answers, additions, messages and reports in order. The single steps of an agent are with its task.
- **Help:** keys, commands and colors.

In a window narrower than 76 columns or with little height, the flow appears as a list, and likewise when a question or the report at the end needs the space.

<div align="center">
<img src="assets/welcome.png" alt="Agento's start screen: at every stage the diagram explains what will happen there" width="900">
</div>

### Keys and commands

| Key | Effect |
|---|---|
| Enter | send; without text open what is selected, else continue |
| Ctrl+J | new line, on Linux also Alt+Enter, on Windows Shift+Enter |
| Esc | back to the flow, there pause the work |
| Tab, Shift+Tab | switch views |
| ↑ ↓ | select a stage or task, else scroll |
| PgUp PgDn, Ctrl+Home, Ctrl+End | scroll by page, to the start, to the end |
| Ctrl+O | all details: every step, diffs, outputs, thoughts of the model |
| Ctrl+P, Ctrl+N | earlier and later inputs |
| Ctrl+C | pause, else clear the input, else quit |

There are no commands for the path itself; it always applies. After `/`, the commands that would do something right now are offered; the help lists them all.

| Command | Effect |
|---|---|
| `/model` | switch the model of the main server; also starts models that are on this computer. `/model keep` writes it to your own configuration, otherwise it applies until Agento exits |
| `/undo` | discard the open order or undo the last one |
| `/apply` | apply unfinished work to the project anyway |
| `/network on`, `/network off` | network for commands in the container; remembered for the project |
| `/container on`, `/container off` | run commands in the container or with your permissions |
| `/export` | save the overall plan, tasks and logs to `.agento/history.txt` |
| `/server` | switch the main server |
| `/search` | search again for `llama-server` and models on this computer |
| `/tools`, `/steps` | mode of the tool calls (for all servers; asks the others again), step limit per attempt |
| `/save` | save servers and models to `agento.toml` |
| `/quit` | quit |

### Configuration

Settings for one project are in `agento.toml` in the project directory, settings for all projects in your own configuration (see above). The project takes precedence. A start command is not allowed in a project, so that a repository from someone else cannot start programs.

```toml
[[endpoint]]
url = "http://localhost:8080/v1"
# model = "qwen4"       # default: the first model the server reports
# context = 32768       # context per slot in tokens, default: what the server states
# tools = "text"        # default: as measured by agento probe, else native
# slots = 2             # requests at once, default: what the server states, else measured

[exec]                  # optional; a project may only lower the values
# workers = 4           # agents at once, default: twice the number of slots, 2 to 8
# heavy = 2             # commands at once, default: by cores and memory

# [checks]              # a task is done only when they pass; without this section Agento looks for some itself
# build = "cargo build"
# test = "cargo test"

[protect]               # optional
# paths = ["docs/interfaces.md", "vendor/"]   # no agent may change these

[limits]                # optional, these are the defaults
steps = 100
shell_timeout = 120
output_chars = 8000
attempts = 3            # this many attempts an agent has for a task, and this many final checks without progress are allowed
review = true           # a reviewer reads every finished task; false turns it off, the final check stays
```

- The default is `native`: the server delivers the tool calls. llama.cpp needs `--jinja` for that. `text` works with every server but took two to three times as long with Qwen 4 in a test. Once [`agento probe`](#measuring) has measured the server, the mode that worked there applies; if the configuration names a model, the mode from that model's measurement.
- Agento runs the [checks](#checks) as soon as an agent reports a task with changes done, `build` first. If one fails, the agent gets the output and keeps working; after three such tries it gives up. The commands run like those of the agents: in the container, or without a container with your permissions. So look at them in a project from someone else before you work there without a container.
- If another task has gone into the merged project since a task began, the checks run once more before the merge: on the task's changes together with the new state. Other tasks wait with their merge that long, so these checks get the next free place for commands. If a check is red there, the same agent takes the task up again; that counts as an attempt.
- If an agent has used up all its attempts or given up, another one continues once with its files. This does not happen when its change undoes what an earlier fix resolved and it then gives up: the task ends there. If on that other agent's last attempt only the reviewer still objects, the change goes into the merged project anyway, the final check is told about it, and the result names the task under `Not proven:`. The same goes for a change on which the reviewer reached no verdict. If it fails otherwise, Agento discards the changes, and the final check plans what is still missing again, in smaller tasks. As long as every final check finds fewer defects than the one before, the work goes on. If things do not get better for `attempts` checks, Agento pauses and says why. Test cases that still fail after their one fix do not count here: no more tasks are planned for them, and the result is delivered with them as not proven, with exit code 2. Enter continues, `/apply` applies it as it is.
- **Metrics:** For every finished task and at the end, Agento counts from the changed files, before and after, how the change alters the size of the project:
  - Lines of code without tests, comments and blank lines. Agento recognizes tests by folders such as `tests/` and names such as `x_test.go` or `a.test.ts`, in Rust also by the `#[cfg(test)]` part of a file.
  - Lines of tests, counted like code.
  - Direct dependencies that the project gains or loses, from `Cargo.toml`, `package.json`, `go.mod`, `pyproject.toml` and requirements files such as `requirements.txt` or `requirements.in`. One that another manifest of the project already names is not new, and packages that the project itself produces are not dependencies.
  - Packages in lock files (`Cargo.lock`, `package-lock.json`, `yarn.lock`, `poetry.lock`, `uv.lock`). A requirements file generated by pip-compile or `uv pip compile` counts the same way.

  The reviewer gets these numbers as facts and objects to growth that the task does not need. The justification is the task itself: if it names a new dependency, that dependency is allowed. The numbers alone reject nothing; without a reviewer Agento only shows them. If there are to be no new dependencies at all, protect the manifests with `[protect]` or write it into `AGENTO.md`.
- The agent's file tools refuse to change what is listed under `[protect]`. If a command changes such a file anyway, the task does not go into the merged project.
- A file `AGENTO.md` in the project holds rules that every agent gets at the start, such as conventions or what counts as frozen.
- If an agent reaches the step limit, repeats the same call with the same result three times, the reviewer finds defects, or the change conflicts with another one, the same agent takes the task up again until `attempts` attempts are used up. If another task got in ahead of it, it gets one more attempt for that, at most as many again.
- `agento doctor` checks what Agento finds on the computer: Git, shell, protection of the commands, model servers with context and slots, the measurement by `agento probe` including the quality per role, checks. It starts nothing while doing so and exits with an error if no task can run this way.
- `agento clean` deletes the folders of agents that nobody uses and that hold no open work, along with their conversations. Finished orders can no longer be undone after that. Projects whose folder no longer exists are only named by `agento clean` and `agento doctor`, because only you know whether a drive is merely missing right now. `agento clean --gone` cleans up their folders instead of those of the current project; what stays because it holds open work is listed with its path, for deleting by hand. Folders from before 0.8.5 name their project only once it is opened again; `--gone` only counts the rest. The metrics of a project (`budgets.json`) survive `agento clean` and go with `--gone` when the project no longer exists.
- `agento status` shows the order of the project with what Agento has counted about it and its tasks, and below that the combined metrics of everything Agento has applied and undone.
- `--steps <N>` overrides `limits.steps` for a single run, for example `agento --steps 5`.
- Without a container, Agento runs commands on Linux with `bash` if present, otherwise with `sh`; on Windows with the Bash from Git for Windows if Git is installed, otherwise with `cmd`. An agent's helper files belong in `$TMPDIR`, one folder per agent outside the project.

### Checks

Checks are commands that must pass before a task is done. Enter your own under `[checks]` in `agento.toml`.

If the section is missing, Agento looks for commands that fit the project itself:

| In the project | Commands |
|---|---|
| `Cargo.toml` | `cargo build --workspace`, `cargo test --workspace`; without a container only if `target` is in `.gitignore` |
| `go.mod` | `go vet ./...`, `go test ./...` |
| `package.json` with a test script that ends by itself | `npm test`; if the project needs packages, only with `node_modules` in the working copy |
| otherwise, if there is code in Python | syntax check of all files with `compileall`, plus the tests with `pytest` or `unittest` if there are any |

- **Before:** While the planner reads, Agento tries them in a fresh copy of your project. What is green, no task may turn red after that. What was red before, Agento only reports.
- **Along the way:** Before a task begins or is merged, Agento tries what fits only now, such as the first tests of a new project. What is green applies to all further tasks from then on.
- **After:** The final check runs them all once more. If a command no longer fits the project after the work, such as `unittest` after a move to `pytest`, it no longer counts.

Without a container these commands also run with your permissions, like those of the agents. Agento writes none of this to your configuration. An empty `[checks]` section turns the search off. In the container every agent has its own packages: if a check needs some that are not in the image, use an image of your own ([Containers](#containers)).

### Measuring

```sh
agento probe
```

measures in one to two minutes the model server that Agento would use, with the model it is serving right now:

```
ok  Model server   http://127.0.0.1:8080/v1
ok  Model          Qwen4-30B-A3B-Q4_K_M, context 32768 per slot
ok  Tool calls     native: 3 of 3 trial calls valid
ok  Speed          first token after 0.40 s with a prompt of 2264 tokens (5660 tokens/s read), then 61 tokens/s written
ok  Parallel       1: 61 · 2: 112 tokens/s in total
ok  Slots          2 according to the server.
```

- **Tool calls:** The model is to call a given tool three times, first as a tool call of the server (`native`) and, if that is not enough, as text (`text`). Native stays as long as it manages at least two of three or text does not manage more.
- **Speed:** how fast the model reads a prompt of filler text, a quarter of its context and at most a little over 2,000 words, and then writes, alone on the server. Every request starts differently so that no cache flatters the numbers.
- **Parallel:** 1, 2, 4 and 8 requests at once, three times each, until the throughput no longer rises noticeably. If the server names its slots, Agento measures only up to that number; otherwise the result is the number of slots.

The result is stored in `probe.json` in Agento's data folder, per address and model. From the next start on, Agento takes from it:

- the tool mode, if the configuration names none: the one from the measurement of the model that the configuration names. If it names no model, the one from the latest measurement at the address; if that does not match the model the server is serving, Agento says so at startup. The mode is fixed before connecting and applies until `/model` or `/server` switches the main server.
- the slots from the measurement of the model the server is serving at that time, if neither the configuration nor the server names any. If there is no measurement for this model, Agento says so at startup.

The measurement writes nothing to `agento.toml`, and neither does `/save`. `agento doctor` shows how old it is.

- If no server is running, `agento probe` starts it the way `agento task` would and stops it again afterwards.
- If llama.cpp is working for someone else at the moment, for example for agents in another window, the measurement waits up to 30 seconds and then aborts without saving anything. Measured alongside other work, the numbers would be wrong.
- If the model calls tools reliably in neither mode, `agento probe` exits with an error; the measurement is saved anyway.
- `--url` and `--model` select another server or another model.
- It measures [several servers](#several-model-servers) one after the other. If the measurement fails on one, it measures the others anyway and then exits with an error.

#### How well the model works

```sh
agento probe --quality
```

measures and saves as above first. Then the model works on small tasks in a sample project that comes with Agento, with the same prompts and tools as in real operation:

```
ok  Implement      4 of 4 tasks solved, 6 steps on average
--  Plan           6 of 8 goals planned right
--  Plan           `chain`: 0 of 2, README.md starts too early
--  Review         5 of 8 pairs right: 7 of 8 flawed changes rejected, 2 of 8 sound ones objected to
--  Review         `usage`: 1 of 2, did not find the error
--  Review         `package`: 0 of 2, wrongly objected to: …
```

- **Implement:** add rules, repair a red check, rename a function everywhere and admit that a task fails because of a protected file.
- **Plan:** two goals for which one task is enough, and two that belong in three. Agento checks whether the tasks say what was asked for and whether they start at the same time or one after the other, as the goal requires.
- **Review:** four pairs of a flawed and a sound change. A pair counts only if the model rejects the flawed one and accepts the sound one.

Agento evaluates the outcome itself, without asking a model. Commands of the model do not run on your computer here: the sample project is in a folder for temporary files, and Agento answers its only command. This needs no container, Python or Git Bash.

At 60 tokens/s this takes about 5 to 10 minutes; Agento states the time for your model beforehand. If two or three of four are right in the first round, a second round follows for that role, unless the first took much longer than estimated. Every finished role is saved at once, so Ctrl+C loses only the one that is running. A later measurement without `--quality` leaves the results in place, and `agento doctor` shows them.

Agento does not choose a model based on this yet. The result shows whether a model is roughly up to a role; for ranking models of similar quality there are too few probes.

## License

The programs in the [releases](https://github.com/MD220411/Agento/releases) are under the [Apache License 2.0](https://github.com/MD220411/Agento/blob/main/LICENSE). They contain libraries by others, which are under their own licenses; the texts of those are in [THIRD-PARTY-LICENSES.md](https://github.com/MD220411/Agento/blob/main/THIRD-PARTY-LICENSES.md), and also come with every release.
