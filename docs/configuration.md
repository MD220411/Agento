[Agento](../README.md) · [Documentation](../README.md#documentation)

# Configuration

Agento needs no configuration. If you want one, there are two files:

- `agento.toml` in the project directory holds the settings for one project.
- Your own configuration holds the settings for all projects: `~/.config/agento/agento.toml`, on Windows `%APPDATA%\agento\agento.toml`.

The project takes precedence. Some things may stand only in your own configuration, so that a repository from someone else cannot decide them:

| Only in your own | So a project cannot decide |
|---|---|
| `start` | which [programs](llama-cpp.md#the-start-command) are started |
| `api_key_env`, `[endpoint.headers]`, `[outside]` | [where your keys and files go](model-servers.md#a-server-on-the-internet) |
| `[voice]` | [who hears you](voice.md#who-hears-you), and whether Agento speaks |
| `network` and `runtime` under `[sandbox]` | what the [commands](containers.md#settings) may reach |

```toml
[[endpoint]]
url = "http://localhost:8080/v1"
# model = "qwen4"       # default: the first model the server reports
# context = 32768       # context per slot in tokens, default: what the server states, else 16384
# tools = "text"        # default: as measured by agento probe, else as tried at the first contact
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

`[[endpoint]]` is explained under [Model servers](model-servers.md), `[sandbox]` under [Containers](containers.md#settings), `[voice]` under [Speak and listen](voice.md).

## Rules for every agent

A file `AGENTO.md` in the project holds rules that every agent gets at the start, such as conventions or what counts as frozen.

## Checks

Checks are commands that must pass before a task is done. Enter your own under `[checks]` in `agento.toml`. If the section is missing, Agento looks for commands that fit the project itself:

| In the project | Commands |
|---|---|
| `Cargo.toml` | `cargo build --workspace`, `cargo test --workspace`; without a container only if `target` is in `.gitignore` |
| `go.mod` | `go vet ./...`, `go test ./...` |
| `package.json` with a test script that ends by itself | `npm test`; if the project needs packages, only with `node_modules` in the working copy |
| otherwise, if there is code in Python | syntax check of all files with `compileall`, plus the tests with `pytest` or `unittest` if there are any |

An empty `[checks]` section turns the search off. Agento writes none of this to your configuration.

### When they run

- **Before the order:** While the planner reads, Agento tries them in a fresh copy of your project. What is green, no task may turn red after that. What was red before, Agento only reports.
- **Along the way:** Before a task begins or is merged, Agento tries what fits only now, such as the first tests of a new project. What is green applies to all further tasks from then on.
- **For every task:** As soon as an agent reports a task with changes done, the checks run, `build` first. If one fails, the agent gets the output and keeps working. After three such tries it gives up.
- **At the end:** The final check runs them all once more. If a command no longer fits the project after the work, such as `unittest` after a move to `pytest`, it no longer counts. One that Agento found and that was never green counts only if the overall plan names the same command.

A check counts as the tests of the project if its name is `test` or if it starts a test runner Agento knows, such as `cargo test`, `npm test` or `pytest`. Agento does not check whether there are any tests.

### Where they run

The commands run like those of the agents: in the [container](containers.md), or without a container with your permissions. So look at them in a project from someone else before you work there without a container. In the container every agent has its own packages: if a check needs some that are not in the image, use [an image of your own](containers.md#the-image).

## Protected files

The agent's file tools refuse to change what is listed under `[protect]`. If a command changes such a file anyway, the task does not go into the merged project. The agents can still read these files.

## Limits

| Key | Meaning |
|---|---|
| `steps` | steps of an agent in one attempt. `--steps` and `/steps` override it |
| `shell_timeout` | seconds a command may take, unless the agent asks for another time, up to 600 |
| `output_chars` | characters of the output of a tool that the model gets to see |
| `attempts` | [attempts for a task](how-it-works.md#attempts-and-what-happens-when-a-task-fails), and final checks without progress |
| `review` | whether a reviewer reads every finished task |

## Metrics

For every finished task and at the end, Agento counts from the changed files, before and after, how the change alters the size of the project:

- **Lines of code** without tests, comments and blank lines. Agento recognizes tests by folders such as `tests/` and names such as `x_test.go` or `a.test.ts`, in Rust also by the `#[cfg(test)]` part of a file.
- **Lines of tests**, counted like code.
- **Direct dependencies** that the project gains or loses, from `Cargo.toml`, `package.json`, `go.mod`, `pyproject.toml` and requirements files such as `requirements.txt` or `requirements.in`. One that another manifest of the project already names is not new, and packages that the project itself produces are not dependencies.
- **Packages in lock files** (`Cargo.lock`, `package-lock.json`, `yarn.lock`, `poetry.lock`, `uv.lock`). A requirements file generated by pip-compile or `uv pip compile` counts the same way.

The reviewer gets these numbers as facts and objects to growth that the task does not need. The justification is the task itself: if it names a new dependency, that dependency is allowed. The numbers alone reject nothing; without a reviewer Agento only shows them. If there are to be no new dependencies at all, protect the manifests with `[protect]` or write it into `AGENTO.md`.
