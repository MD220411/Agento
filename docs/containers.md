[Agento](../README.md) · [Documentation](../README.md#documentation)

# Containers

A container is a closed-off Linux on your computer: a program in it sees only what it is given. Podman and Docker are programs that run containers.

Agents run commands that a model has written. If Podman or Docker is installed, Agento runs each agent's commands in a container of its own.

> [!WARNING]
> Without Podman, Docker or, on Linux, [Bubblewrap](#without-podman-and-docker), the agents' commands run with the permissions of your user account. They start in their [working copy](working-copy.md) but can reach everything on the computer. In that case, save your state in Git first, and in a project from someone else look at its [checks](configuration.md#checks) before you begin: they run the same way.

## Set up Podman

```sh
agento setup
```

[This](llama-cpp.md#set-it-up-with-agento-setup) looks for Podman and Docker before anything else. If one works, it stays, and nobody asks. If there is none, Agento says what it would do and what that costs, and does it after Enter. `n` leaves containers out. Whatever goes wrong there, the rest of the setup goes on. If Podman is not there then, Agento works without containers as before. If it is there but does not work yet, [Agento runs no commands](#if-it-does-not-work) until it does: run `agento setup` again. `agento setup --yes` never installs Podman, because somebody has to be there who may allow it.

**Linux:** Agento shows the lines for your package manager and runs them with `sudo`, which may ask for your password and shows nothing while you type it. On Debian and Ubuntu these are `sudo apt update` and `sudo apt install podman uidmap`. It also knows Fedora, Arch, openSUSE, Alpine and what is like them. The package manager itself says how much it downloads, 20 to 130 MB, and asks before it begins. If Git is missing, it comes with Podman. If your user may not set up containers yet, because there are no numbers for it in `/etc/subuid` and `/etc/subgid`, Agento shows the line that adds them, and `podman system migrate`, which stops containers of yours that run.

**Windows 11:** up to three things, all named in one question. They need about 2 GB of free disk, 3.5 GB with WSL.

| What | Download | What it asks of you |
|---|---|---|
| WSL, if it is missing or older than 2.5.1 | up to 368 MB from Microsoft | administrator rights, once, and a restart if it was missing. You can finish the rest of the setup first. After the restart, run `agento setup` again: it goes on with Podman. An update stops what runs in WSL |
| Podman 6.2.1 | 29 MB from its [releases](https://github.com/podman-container-tools/podman/releases), with a checksum that Agento knows | nothing: it is installed for you alone, without administrator rights |
| the Linux for its containers, unless an earlier Podman has left it | 304 MB from quay.io, about 1 GB on the disk | nothing |

**Windows 10:** Podman 6 does not run there, so Agento installs nothing. It takes a Docker that you install yourself.

At the end, a small container (`busybox`, 2 MB from Docker Hub) runs once to prove it, and nothing of it stays. If it does not run, the next `agento setup` tries it again, and `agento doctor` says so until then. A Podman or Docker that was there before is not tried. Then you can choose the [images](#the-image) for your languages. They are large, so without a choice none comes: the first order downloads the one it needs.

From then on, Agento starts Podman's Linux on Windows when it is needed and stops it again afterwards.

**Not tried yet:** On Windows, this part of the setup has run only against stand-ins for WSL, for Podman and for their installation. On Linux it has run with the real package managers, but inside containers, where the kernel allows less than on a computer. If something goes wrong, [tell us](https://github.com/MD220411/Agento/issues/new/choose) and install it yourself.

### Install it yourself

**Linux:**

```sh
sudo apt install podman uidmap   # Debian, Ubuntu; elsewhere podman alone, with your system's package manager
```

**Windows:** Podman runs its containers in WSL. If you do not have that, install it once in a PowerShell as administrator, and restart the computer if you are asked to:

```powershell
wsl --install --no-distribution
```

Then install Podman:

```powershell
winget install Podman.CLI
```

In a new terminal, set up its Linux environment, also once:

```powershell
podman machine init
```

### If it does not work

If Podman or Docker is installed but does not work, Agento runs no commands rather than starting them unprotected. That is also so after an `agento setup` that got Podman but no container that runs. `agento doctor` and `agento setup` then say what is wrong and what helps. They do not install it again:

- **Podman has no Linux yet,** on Windows, or **may not set up containers for your account yet,** on Linux: `agento setup` puts that right.
- **Podman's Linux has another name** than the usual `podman-machine-default`, on Windows: Agento uses it while it runs, but does not start it. `podman machine start` with that name does.
- **Docker does not answer:** start it. On Linux, your user also has to be [allowed to use it](https://docs.docker.com/engine/install/linux-postinstall/).
- **Podman does not answer** on Windows: `podman machine stop` and then `podman machine start`.
- **Podman does not work and Docker does:** Agento takes Podman first. With `runtime = "docker"` in your own [configuration](#settings) it takes Docker.
- **Virtualization is off:** Windows needs it for containers. Switch it on in the settings of the computer that you reach before Windows starts (BIOS or UEFI). Intel calls it VT-x, AMD SVM. [Microsoft shows how](https://support.microsoft.com/windows/enable-virtualization-on-windows-c5578302-6e43-4b4b-a449-8ced115f58e1).

Until that works, there are two ways to go on:

- **On Linux with [Bubblewrap](#without-podman-and-docker),** write `runtime = "bwrap"` under `[sandbox]` into your own [configuration](#settings). Agento then works as it did before there was Podman. Delete the line once Podman works.
- **Everywhere,** `agento --no-container` runs commands with your permissions.

## What a command can see

- **Files:** only the working copy of the project, under `/work`. Your other files, environment variables and programs do not exist there.
- **Network:** off. `/network on` turns it on, for example to download packages. Agento remembers this for the project until `/network off` closes it again; the note is kept with Agento's data, not in the project. If a command lacks the internet, Agento points it out.
- **Git:** `.git` is read-only, because Git later runs programs stored there outside the container. That is why you have to commit yourself.
- **Packages, caches and build results** are kept per project in a volume of their own, not in the project folder, and they persist.

The container starts in the background and ends with Agento, even if Agento crashes.

## The image

The first time, Agento pulls the matching image (300 to 600 MB): `rust`, `golang` or `node`, depending on the project, otherwise `python`. For a new project the planned files decide. The image also contains Git, a C compiler and `make`.

The `python` image has no `pytest`, and Agento does not install it. If the tests of a project need it, they stay red, so they guard nothing, and Agento says so during an order. Build an image that has it from a file `Containerfile`:

```dockerfile
FROM docker.io/library/python:3
RUN pip install pytest
```

```sh
podman build -t localhost/python-pytest -f Containerfile .   # or: docker build …
```

Then enter `image = "localhost/python-pytest"` under `[sandbox]` in the project's `agento.toml` and start Agento again: it reads the image only at the start. The same way an image gets other packages that your project needs.

## Settings

```toml
[sandbox]
image = "docker.io/library/rust:slim"   # also in the project's agento.toml
network = true                          # only in your own configuration
runtime = "docker"                      # only in your own: "podman", "docker", "bwrap" or "none"
```

For a single run there are `--network` and `--no-container`, in the interface `/network` (remembered for the project) and `/container`. During the work they take effect as soon as you pause and continue.

## Without Podman and Docker

On Linux, Agento sandboxes commands with Bubblewrap (`bwrap`) if it is installed. They see the programs and files of the computer but write only to the agent's work folder and to `$TMPDIR`, have no network and cannot get at `~/.ssh`, `~/.gnupg`, cloud credentials, variables holding tokens, your own [configuration](configuration.md) of Agento, which can hold keys, and the [logs of your orders](working-copy.md#the-log-of-an-order). This protects less than a container, which shows only the project: your other files stay readable. The status line then says `bwrap`. `runtime = "bwrap"` demands this level and aborts if it is not available.

Without any of these, commands run on Linux with `bash` if present, otherwise with `sh`; on Windows with the Bash from Git for Windows if Git is installed, otherwise with `cmd`. An agent's helper files belong in `$TMPDIR`, one folder per agent outside the project.

## Free disk space

[`agento setup --remove`](install.md#remove) lists what Agento keeps with its size, also the volumes of your projects, and deletes it after Enter. It leaves the images, because others may use them.

By hand, in PowerShell or Bash and while no order is open:

```sh
podman volume rm $(podman volume ls -q --filter name=^agento-)   # packages, caches and build results of all projects, with Docker also those of other users
podman image prune -a                                            # all images without a container, also those not from Agento
```
