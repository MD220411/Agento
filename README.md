<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/logo-dark.svg">
  <img src="assets/logo-light.svg" alt="Agento" width="300">
</picture>

### Builds software projects with AI models on your own computer

You describe a project. Agento plans it, splits it into tasks, has several agents work on them and tests the result.<br>
At the end it says what passed, what is not proven and what nobody looked at.

[![Release](https://img.shields.io/github/v/release/MD220411/Agento?label=Release&color=3d73b3)](https://github.com/MD220411/Agento/releases/latest)
![Platforms](https://img.shields.io/badge/Platforms-Windows%20%C2%B7%20Linux-555555)

[Quick start](#quick-start) · [What to expect](#what-to-expect) · [How it works](#how-it-works) · [Documentation](#documentation) · [Releases](https://github.com/MD220411/Agento/releases)

<br>

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="assets/flow.png">
  <source media="(max-width: 600px)" srcset="assets/order-phone.gif">
  <img src="assets/order.gif" alt="An order in Agento's interface: it is typed in, planned and split into six tasks. Agents work on them, one task goes back because of a defect, all are merged. The final check finds two more defects, which become new tasks. At the end stands what passed, what is not proven and what nobody looked at." width="900">
</picture>

<sub>An order in half a minute, with sample data. A real one takes from half an hour to many hours.</sub>

</div>

Agento is a single program for the terminal. The models run on your computer or on one in your network, with [llama.cpp](docs/llama-cpp.md) or [another model server](docs/model-servers.md) such as Ollama or LM Studio. What you ask Agento to build is called an *order* here.

This repository holds the finished programs and their documentation, not the source code.

## Is it for you?

**Yes**, if you want a whole program or a larger change to an existing project, and can leave the computer to it for some hours.

**No**, if you want to talk about code or change one line: every order gets a plan, tasks, reviews and a final check. There is no version for macOS or ARM.

## Quick start

You need Windows or Linux on a computer with a processor by Intel or AMD. The model we measured needs about 36 GB of graphics and main memory together, such as 12 and 24, and 40 GB of free disk, a [smaller and weaker one](docs/llama-cpp.md#which-model) 24 GB and 20 GB (calculated, not measured).

> [!WARNING]
> The agents run commands that a model has written. With [Podman or Docker](docs/containers.md), these see only a copy of your project and have no network. Without that, they run with your permissions and can reach everything on the computer.

**1. Get** [Git and the driver of your graphics card](docs/install.md#git-and-the-driver).

**2. Install Agento.** On Windows, press the Windows key, type `powershell`, press Enter and paste:

```powershell
irm https://raw.githubusercontent.com/MD220411/Agento/main/assets/install.ps1 | iex
```

On Linux, in a terminal. Without `curl`, as on a new Ubuntu, write `wget -qO-` in place of `curl -fsSL`:

```sh
curl -fsSL https://raw.githubusercontent.com/MD220411/Agento/main/assets/install.sh | sh
```

This puts [one program of 8 MB](docs/install.md) into your account. It is not signed, so Windows may warn of it. The same line updates it later. You can also install it [by hand](docs/install.md#by-hand).

**3. Set it up.** The line offers this at once, and later `agento setup` does it. It gets what is missing, and says before each part what it does and downloads:

- **[Podman](docs/containers.md#set-up-podman)** keeps the commands of the models away from your files. On Windows 11 it can need administrator rights and a restart. On Windows 10 it does not run: there you need a Docker that you install yourself.
- **[llama.cpp](docs/llama-cpp.md),** 30 MB, runs the model.
- **[A model that fits your computer](docs/llama-cpp.md#which-model),** 12 or 33 GB, with 0.7 GB more for a card by NVIDIA.

If you have Docker, or another [model server](docs/model-servers.md) that runs, that part is left out. Nobody has tried all of this on a real computer yet: if it fails, get [Podman](docs/containers.md#install-it-yourself) and [the rest](docs/llama-cpp.md#install-it-yourself) yourself.

**4. Give it an order.** Open a new terminal, because the old one may not know `agento` yet. In a new folder, or in that of a project:

```sh
mkdir ~/notes
cd ~/notes
agento doctor   # says what is still missing
agento
```

Write what you want and press Enter, for example:

> Build a program `notes.py` in Python, without packages. It keeps notes in `notes.json` in the current folder. `new TEXT` adds a note and prints its number, `list` shows all with their numbers, `delete NUMBER` removes one. An unknown number is an error: one line on stderr, exit code 3.

Be precise: the final check goes through your words sentence by sentence.

## What to expect

Single runs, two of the notes, with Qwen4-35B-A3B on computers with one graphics card of 12 or 16 GB. The hidden tests are our own, written before the runs, and no model saw them. *Not proven* are test cases of Agento's own that still failed at the end.

| Order | Time | Delivered | Hidden tests |
|---|---|---|---|
| Notes: three commands | 37 and 25 min | yes, twice | none written |
| Household accounts: 20 commands | 4 h 34 min | yes, 5 not proven | 55 of 56 pass |
| Stock keeping: extend a program | 5 h 32 min | yes, 18 not proven | 48 of 50 pass |
| Task board: server and web page | stopped after 7 h | **no** | 43 of 50, then 2 to 7 |

- **The same model writes, reviews and tests.** It finds real defects, but in ten runs about three of four that it reported were none. Correcting those can make a project worse, as it did with the task board. Read the result before you commit it.
- **Not measured yet:** programs of more than about two thousand lines, orders in English, servers other than llama.cpp, speaking and reading aloud.
- **A smaller model did worse:** `gpt-oss-20b` passed 42 to 45 of the 56 tests of the household accounts.

[What we measured](docs/measurements.md) also says what went wrong.

## How it works

1. **Planner:** reads your project and writes the overall plan. If something is unclear, you [talk it through](docs/talk.md) first.
2. **Split:** the plan becomes tasks, each with its own task plan.
3. **Agents:** two to eight work at a time, each on one task in its own copy of the project.
4. **Review and test:** the project's checks run, and a reviewer reads the change. Defects go back to the agent.
5. **Merge:** finished tasks go one at a time into the merged project, a copy next to yours.
6. **Final check:** testers write test cases from your order, and Agento runs them. Defects become new tasks.
7. **Result:** all goes into your project, with a [report](docs/result.md).

You can add to a running order, or pause it with Esc and go on later, also after a restart. Agento can [read its questions aloud](docs/voice.md), and with a speech server you can speak your answers.

## What it does to your computer

- **Your project** changes only at the end, uncommitted. `/undo` takes the whole order back. Without Git, with submodules and in very large projects there is [no copy](docs/working-copy.md#when-there-is-no-copy): then every change is made at once and stays.
- **Network:** Agento talks to your model server and your speech server. [`agento serve`](docs/browser.md) shows all your projects in the browser, on a page that only this computer can reach. A model server [on the internet](docs/model-servers.md#a-server-on-the-internet) gets nothing before you allow it. A speech server needs no such permission: only you can enter its address. [`agento setup`](docs/llama-cpp.md#set-it-up-with-agento-setup) and `agento update` download programs and models, Podman or Docker an image the first time.
- **Files:** the program and its folder in your `PATH`, its [data and your configuration](docs/working-copy.md#where-the-data-is), and what `agento setup` gets. [Remove](docs/install.md#remove) says how to delete it, the model too, and what stays, such as Podman and WSL.

## Documentation

| Page | What it is about |
|---|---|
| [Install, update, remove](docs/install.md) | the line, by hand, requirements, checksums |
| [llama.cpp](docs/llama-cpp.md) | `agento setup`, models, the start command |
| [Model servers](docs/model-servers.md) | Ollama, LM Studio, others, several at once, context, trouble |
| [The interface](docs/interface.md) | giving an order, stepping in, keys, commands |
| [The talk before the plan](docs/talk.md) | questions, answers, the brief |
| [Speak and listen](docs/voice.md) | speaking, reading aloud |
| [All projects in the browser](docs/browser.md) | `agento serve`: what it shows, who can read it |
| [How it works](docs/how-it-works.md) | the path in detail |
| [Read the result](docs/result.md) | every line at the end |
| [Your project and the copies](docs/working-copy.md) | your files, Agento's data |
| [Measure your model](docs/probe.md) | speed, tool calls, quality |
| [Containers](docs/containers.md) | protection from commands |
| [Configuration](docs/configuration.md) | `agento.toml`, checks, protected files, limits |
| [Scripts and the command line](docs/command-line.md) | `agento task`, exit codes, all commands |
| [What we measured](docs/measurements.md) | whole orders and their hidden tests |

## Questions and faults

[Open an issue](https://github.com/MD220411/Agento/issues/new/choose) with the output of `agento doctor`, without the paths and addresses that nobody should see. For a security problem, see [SECURITY.md](.github/SECURITY.md).

## License

The programs in the [releases](https://github.com/MD220411/Agento/releases) are under the [Apache License 2.0](https://github.com/MD220411/Agento/blob/main/LICENSE). The licenses of the libraries in them are in [THIRD-PARTY-LICENSES.md](https://github.com/MD220411/Agento/blob/main/THIRD-PARTY-LICENSES.md).
