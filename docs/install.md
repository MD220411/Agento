[Agento](../README.md) · [Documentation](../README.md#documentation)

# Install, update, remove

On Windows, in PowerShell:

```powershell
irm https://raw.githubusercontent.com/MD220411/Agento/main/assets/install.ps1 | iex
```

On Linux, in a terminal:

```sh
curl -fsSL https://raw.githubusercontent.com/MD220411/Agento/main/assets/install.sh | sh
```

If the terminal finds no `curl`, as on a new Ubuntu, write `wget -qO-` in place of `curl -fsSL`. The same line updates Agento later. This is what it does:

1. It downloads the program of the newest release, about 8 MB, compares it with the checksum there and puts it into `%LOCALAPPDATA%\Programs\Agento`, on Linux into `~/.local/bin`. That is for your account alone: it needs no administrator rights and no restart.
2. It asks whether this folder may go into the `PATH` of your account, so that every new terminal finds `agento`. On Linux that is a line in `~/.bashrc` or `~/.zshrc`. For other shells it shows you the line.
3. It asks whether to start [`agento setup`](llama-cpp.md#set-it-up-with-agento-setup), which gets what is still missing, such as Podman and a model.

Enter means yes, and `n` leaves the step out. Without a terminal it asks nothing and does only the first. If the first fails, it says why, and an Agento that you had before stays as it was. You can read it before you run it: [install.ps1](../assets/install.ps1), [install.sh](../assets/install.sh).

- **Windows may warn of the program,** because it is not signed, above all if you download it with a browser. A virus scanner or Smart App Control can also refuse to start it. Then the script says so and leaves everything as it was.
- **Behind a proxy,** set `HTTPS_PROXY` to its address first, on Linux `https_proxy`.
- **In a window with administrator rights** it installs Agento but does not start the setup, which needs none: open an ordinary window for that.
- **Not tried yet:** We have run the scripts in Debian, Alpine and Fedora and on one Windows 11, there without changing its `PATH`. Nobody has used them on a new computer.

## By hand

On Windows, in PowerShell:

```powershell
$dir = "$env:LOCALAPPDATA\Programs\Agento"
New-Item -ItemType Directory -Force $dir | Out-Null
Invoke-WebRequest https://github.com/MD220411/Agento/releases/latest/download/agento-x86_64-pc-windows-msvc.exe -OutFile "$dir\agento.exe"
[Environment]::SetEnvironmentVariable("Path", [Environment]::GetEnvironmentVariable("Path", "User") + ";$dir", "User")
```

On Linux:

```sh
mkdir -p ~/.local/bin
curl -fL -o ~/.local/bin/agento https://github.com/MD220411/Agento/releases/latest/download/agento-x86_64-unknown-linux-musl
chmod +x ~/.local/bin/agento
echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.bashrc
```

Then open a new terminal.

## What you need

| What | Which |
|---|---|
| System | Windows or Linux on x86_64, which means a processor by Intel or AMD |
| Memory | for the better of [our two models](llama-cpp.md#which-model) about 36 GB of graphics and main memory together, for the smaller one about 24 GB: [what fits](llama-cpp.md#what-fits) |
| Free disk space | about 40 GB for the better model, about 20 GB for the smaller one. That is the model itself (33 or 12 GB), llama.cpp (2 GB with a card by NVIDIA), an image for the containers and some room to spare |
| [Git](#git-and-the-driver) | version 2.26 or later. Without Git there is no [working copy](working-copy.md), which means only one agent at a time and no `/undo`. `agento setup` says so if it is missing, and on Linux gets it together with Podman |
| A model | [llama.cpp](llama-cpp.md) with a GGUF model on this computer, both of which `agento setup` gets if they are missing, or [another server](model-servers.md) with an OpenAI-compatible API, such as Ollama or LM Studio with a model |
| [Podman or Docker](containers.md) | recommended: the agents' commands then run in containers. `agento setup` gets Podman on Linux and on Windows 11 if both are missing |

`agento setup` looks at the memory and the disk before it offers a model. `agento doctor`, run in the folder of a project, checks the rest and [says what is missing](command-line.md#agento-doctor).

## Git and the driver

**Windows,** in PowerShell:

```powershell
winget install Git.Git
```

**Linux:**

```sh
sudo apt install git   # Debian, Ubuntu; otherwise with your system's package manager
```

A model runs much faster on a graphics card, but only if the driver of that card is there. On Windows, get it from the maker: [NVIDIA](https://www.nvidia.com/drivers), [AMD](https://www.amd.com/support) or [Intel](https://www.intel.com/content/www/us/en/support/detect.html). On Linux, install it with your system's package manager. Debian and Ubuntu also need `sudo apt install libvulkan1`, and for cards by AMD and Intel `mesa-vulkan-drivers`. If you do not know whether it is there, go on: `agento setup` says which card it finds before you choose a model.

## The program

Agento is a single file of 7 to 8 MB. The Linux program is linked statically and needs no libraries of the system. It can be in any folder of your `PATH`. All versions from 0.9.2 on are listed under [Releases](https://github.com/MD220411/Agento/releases).

| File | For |
|---|---|
| `agento-x86_64-pc-windows-msvc.exe` | Windows |
| `agento-x86_64-unknown-linux-musl` | Linux |
| `SHA256SUMS` | the checksums of both |
| `THIRD-PARTY-LICENSES.md` | the licenses of the libraries in them |

The files named *Source code* on the release page are made by GitHub and contain only this documentation.

## Check the download

The line above does this itself. After an installation by hand, the sum that these commands print has to be in the file `SHA256SUMS` of the same [release](https://github.com/MD220411/Agento/releases).

Windows, in PowerShell:

```powershell
(Get-FileHash "$env:LOCALAPPDATA\Programs\Agento\agento.exe").Hash.ToLower()
```

Linux:

```sh
sha256sum ~/.local/bin/agento
```

`agento update` checks the sum itself and replaces the old program only if it is right.

## Update

```sh
agento update           # install the latest version
agento update --check   # only check for one
```

Agento looks for a new version only when you run this command. If the connection breaks, the download goes on where it stopped. If it cannot, or if you stop it, the next `agento update` goes on from there, unless a newer version has come out by then.

## Remove

1. Close Agento and delete what it has downloaded:

   ```sh
   agento setup --remove
   ```

   This lists the llama.cpp and the models that `agento setup` got and the volumes of your projects, with their sizes, and deletes them after Enter. On Windows it starts Podman for that and stops it again. If an Agento is still open, it says in which project, and deletes nothing.

   What it did not put there stays: a model beside those, and volumes of projects that are not known here, perhaps those of another user. So does what others may use: Podman or Docker with its images, WSL and Microsoft's Visual C++ runtime. If `models` is a link to another disk, Agento's own models there go, and all else on it stays. You remove these yourself, on Windows under *Settings*, *Apps*, on Linux with your package manager.

   To free the disk of the images before that, use `podman image prune -a`. On Windows, `podman machine rm` deletes Podman's Linux with all its images, containers and volumes, **also those of other programs**.
2. Delete the program: `~/.local/bin/agento` and the line for `PATH` in `~/.bashrc` or `~/.zshrc`, on Windows the folder `%LOCALAPPDATA%\Programs\Agento` and its entry in `PATH`.
3. Delete [its data and your configuration](working-copy.md#where-the-data-is). Finished work is in your projects and stays there.
4. In a project there can be an `agento.toml`, if you used `/save`, and a folder `.agento`, if you used `/export`.
5. Delete a model that you got yourself. It is in the folder `models` in your home folder, or where else you have put it. One that llama.cpp got with `-hf` is under `.cache/huggingface/hub` in your home folder.
6. If you installed llama.cpp yourself, remove it with `winget uninstall llama.cpp`, on Linux by deleting the folder `~/llama.cpp`.
