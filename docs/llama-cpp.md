[Agento](../README.md) · [Documentation](../README.md#documentation)

# llama.cpp

[llama.cpp](https://github.com/ggml-org/llama.cpp) is the program that runs a model on your computer. Agento can get it and a model for it, start it and stop it again. If you use [another model server](model-servers.md), you do not need this page.

## Set it up with `agento setup`

```sh
agento setup
```

This looks at the computer, says what is missing and how much it downloads, and asks before each part. If no model can fit, it says that first. First come [containers](containers.md#set-up-podman), if there is neither Podman nor Docker. This page is about the rest: llama.cpp, which then says what graphics card there is, and the model. Enter gets llama.cpp, the number of a model that model, and `n` changes nothing. An Enter in the first 0.7 seconds after a question does not count. If the only model to choose is there already, Enter starts it, unless llama.cpp for cards by NVIDIA still has to be downloaded for it: then you type its number. If you or something else interrupts it, the next `agento setup` goes on from there, also in the middle of a model. `agento setup --yes` does not ask, for scripts. It never installs Podman or downloads a model, and if there are several, it starts none and says so.

An `agento` that is open beside it waits for the setup, also with your order. It leaves the model alone while that is checked, and starts it by itself as soon as the command is in your configuration.

- **llama.cpp:** Agento downloads the ready-made program for Windows or Linux from the [releases of llama.cpp](https://github.com/ggml-org/llama.cpp/releases), about 30 MB, in the version that this version of Agento names, and checks its checksum. It is under the [MIT license](https://github.com/ggml-org/llama.cpp/blob/master/LICENSE) and made for graphics cards by any maker with a Vulkan driver. If it finds none, Agento says so, and the processor does the work, which is much slower. On Linux it needs a system as new as Debian 12 or Ubuntu 22.04.
- **Microsoft's Visual C++ runtime,** only on a Windows that lacks it: another 19 MB, from Microsoft. Windows asks for administrator rights for that.
- **The model:** Agento offers [two](#which-model), as far as they [fit](#what-fits), and says what each means on this computer. Models that are there already stand first in the list.
- **CUDA,** only for a card by NVIDIA and together with a model: the same llama.cpp made for these cards, another 656 MB on Windows and 672 MB on Linux. We measured our models with CUDA, though with other versions of llama.cpp. Two thirds of it are libraries of NVIDIA under [NVIDIA's own license](https://docs.nvidia.com/cuda/eula/index.html). If it cannot be had or does not run with your driver or your system, Agento says so and uses Vulkan.
- **The check:** Agento starts the model once and lets it find a name at the beginning of a long text and call a tool with it. Only if that works does the [command](#the-start-command) go into your own configuration. On some graphics cards a model starts, but writes garbage: then Agento says so, offers the other one and remembers it for the next time. It also says how fast the model writes here.

What is there already stays as it is:

- **A model server that runs,** such as [Ollama or LM Studio](model-servers.md) with a model, or a start command that you have: there is nothing to set up but containers. Ollama and LM Studio load their model for that, to say its context, and if it is too small, Agento says how to set more. An Ollama that has only a model of its cloud does not count: the setup says so and goes on. If the program or a file of the model in the start command is gone, Agento says so, or lets you choose again if it was a model of the setup.
- **A `llama-server` of your own:** Agento uses it and downloads only a model, if you choose one.
- **A server that you enter in your configuration meanwhile,** while a model is downloaded or checked: Agento adds nothing behind it, because the first server there is the one that counts. It says so and keeps the model.
- **What Agento has brought itself** is the only thing it ever replaces: the start command, if you choose again, and its llama.cpp. After an update of Agento that names a newer one, `agento setup` gets that while no model server runs. The old one goes once the new one works, unless one of your start commands still names it.

**Not tried yet:** On Linux, `agento setup` has got the real llama.cpp for Vulkan and asked it for graphics cards, in containers without one. All the rest of this part has run only against stand-ins, with files of a few megabytes: nobody has got a model, the llama.cpp with CUDA, or anything on Windows with it. If something goes wrong, [tell us](https://github.com/MD220411/Agento/issues/new/choose) and [get both yourself](#install-it-yourself).

## Install it yourself

**Windows:** `winget install llama.cpp`, then open a new terminal. This version works with every graphics card that supports Vulkan.

**Linux:** Download an archive from the [releases of llama.cpp](https://github.com/ggml-org/llama.cpp/releases): `ubuntu-vulkan-x64` for most graphics cards, also those of NVIDIA, or `ubuntu-x64` without one. The archives are in the releases named `b` and a number; the one marked *Latest* has none. Unpack yours into a folder in which Agento looks for it:

```sh
mkdir -p ~/llama.cpp
tar -xzf llama-*-bin-ubuntu-vulkan-x64.tar.gz -C ~/llama.cpp --strip-components=1
~/llama.cpp/llama-server --version
```

> [!NOTE]
> Agento looks for a program named `llama-server`. The install script on llama.cpp's own page installs one that is named `llama` instead.

**The model:** This puts the better of [our two](#which-model), 33 GB, into `models` in your home folder. On Linux, write `curl` instead of `curl.exe`. If it breaks off, repeat the last line:

```sh
mkdir ~/models
cd ~/models
curl.exe -L -C - -O "https://huggingface.co/ggml-org/Qwen4-35B-A3B-GGUF/resolve/main/Qwen4-35B-A3B-Q4_K_M-0000[1-3]-of-00003.gguf"
```

Then run `agento setup` once more, or open `agento`: both find it there.

**Or let llama.cpp get it:** If you start it with `-hf`, it downloads a model itself. On Linux, write `~/llama.cpp/llama-server`:

```sh
llama-server -hf ggml-org/Qwen4-35B-A3B-GGUF:Q4_K_M -c 65536 -np 2 --jinja
```

The first start downloads 33 GB. Wait until it prints `listening on http://127.0.0.1:8080`, and leave it running. Agento finds the server, and starts it by itself from the next time on. Such a server asks Hugging Face for its model at every start, also when it is already here. With `--offline` in the start command it does not.

## Which model

`agento setup` offers the two that we have measured:

| Model | Download | What we know |
|---|---|---|
| [Qwen4-35B-A3B](https://huggingface.co/ggml-org/Qwen4-35B-A3B-GGUF), `Q4_K_M` | 32.9 GB | the best so far, [measured](measurements.md) with whole orders: this file on an NVIDIA card with 16 GB, on one with 12 GB a sister version (UD-IQ4_XS by Unsloth, with drafting) |
| [gpt-oss-20b](https://huggingface.co/ggml-org/gpt-oss-20b-GGUF) | 12.1 GB | smaller and weaker: it solved about half of our test tasks, and [no large order](measurements.md#a-smaller-model) passed all its tests, so the result is not guaranteed |

Both come from Hugging Face, from fixed revisions whose checksums Agento knows, and are under the Apache 2.0 license; for `gpt-oss-20b`, OpenAI adds a [usage policy](https://huggingface.co/openai/gpt-oss-20b/blob/main/USAGE_POLICY) of two sentences. They go into the folder `models` in [Agento's data folder](working-copy.md#where-the-data-is). If that disk is too small, the setup names the command that links this folder to another one. Qwen4 belongs on an SSD: a third of its file is a table that llama.cpp reads from the disk while the model writes.

### What fits

That depends on the memory of the graphics card and on the main memory:

| Graphics card | 16 GB main memory | 24 GB | 32 GB | 48 GB and more |
|---|---|---|---|---|
| none, or one in the processor | nothing | `gpt-oss-20b` | `gpt-oss-20b` | Qwen4, on the processor |
| 6 GB | nothing | `gpt-oss-20b` | Qwen4, slower | Qwen4, slower |
| 8 or 10 GB | `gpt-oss-20b` | `gpt-oss-20b` | Qwen4, slower | Qwen4, slower |
| 12 GB | `gpt-oss-20b`, two slots | Qwen4 | Qwen4, two slots | Qwen4, two slots |
| 16 GB | `gpt-oss-20b`, two slots | Qwen4, two slots | Qwen4, two slots | Qwen4, two slots |
| 24 GB | Qwen4, two slots | Qwen4, two slots | Qwen4, two slots | Qwen4, two slots |

With two slots, [two agents](model-servers.md#how-many-agents-work) get answers at once. Each slot has a context of 32k.

**The table is calculated,** for cards of which about nine tenths are free: 5.4 GB of 6, 7.2 of 8, 9.1 of 10, 11.1 of 12, 14.6 of 16 and 22.5 of 24. What other programs hold of the card right now does not count, so close games and browsers before you choose; if they cost you a better model, the setup says how much must be free. We measured orders only on NVIDIA cards with 12 and 16 GB. On smaller cards most of Qwen4 runs in main memory, and users report between 5 and 40 tokens per second there; we measured 56 to 75 for one agent alone. Cards by AMD and Intel are not tried, and of several cards the setup uses one.

If neither model fits, the setup downloads none and says what else there is: a model server on [another computer in your network](model-servers.md#a-server-on-another-computer) or [on the internet](model-servers.md#a-server-on-the-internet).

### Another model

Other models work too, but we cannot promise the result: put a GGUF file into the folder `models` in your home folder, or into another of the [usual places](#how-agento-finds-and-starts-it), and run `agento setup` again. A model in several files needs all of them. [`agento probe --quality`](probe.md#how-well-the-model-works) shows in some minutes whether it is roughly up to the work.

**To choose again,** for example with a new graphics card, delete the `[[endpoint]]` in your own [configuration](configuration.md) that the setup has written, and run `agento setup` again. It offers the choice by itself if its model is gone, or if it was put on the processor and there is a graphics card for it by now.

## How Agento finds and starts it

1. If a server is already running, Agento uses it. With no address configured, it looks on ports 8080 and 9931, the default ports of llama.cpp, then wherever a running `llama-server` listens according to its start command, and last for [Ollama and LM Studio](model-servers.md).
2. Otherwise it runs the start command it remembers. If a file that this needs is gone, such as one part of the model, Agento names it and starts once it is there again.
3. If it knows none, it searches for `llama-server` and GGUF models in the usual places. A single model starts right away; with several, you choose, and the list shows size and folder. If your configuration has a command for that model, Agento takes it. If it finds nothing, it says whether `llama-server` or a model is missing, or that the one from `agento setup` has not worked here yet, and what to do. `/search` searches again without a restart. A `llama-server` that you have installed counts before the one from `agento setup`.

The usual places are `PATH` for the program, and for the program and the models the folders `llama.cpp`, `LlamaCpp` and `models` in your home folder (on Windows also on every drive, on Linux also in `/`, `/opt` and `/srv`), the caches of llama.cpp and Hugging Face, the models of LM Studio, and what `agento setup` has got.

**Is llama.cpp already set up?** Start it once as usual and then open `agento`. Agento takes over the program and its parameters, on Linux also the working directory and the environment variables of llama.cpp, and starts the server the same way from then on. On Windows it cannot see those two: give the model with its full path, and settings as parameters.

On closing, Agento stops only the server it started itself. Another window that is working with it then starts it again.

## The start command

It is in your own [configuration](configuration.md):

```toml
[[endpoint]]
url = "http://127.0.0.1:8080/v1"
start = ["llama-server", "-m", "/models/qwen4.gguf", "--port", "8080", "-c", "65536", "-np", "2", "--jinja"]
```

Agento never overwrites a remembered command on its own. To change it, edit the file, delete `start`, or start a model with `/model` in the interface and keep it with `/model keep` once it is loaded. If the file lists another server first, Agento remembers no command, and `/model keep` writes nothing: the first one is the main server at every start. Only a server that the project, `--url` or `/server` names gets its command behind another one, because Agento then finds it by its address.

Where Agento starts another model than the one that an `[[endpoint]]` was set up for, `model`, `context`, `slots` and `tools` of the old one no longer fit. Agento leaves them in the file as comments.

[How many agents work](model-servers.md#how-many-agents-work) says what a command that Agento writes itself sets, and when two slots are worth it.

Next to the file is `server.log` with the output of the last start. If `agento setup` tried a model with CUDA first and then with Vulkan, `server-cuda.log` has that of the first try. If the server does not answer a minute after its start, Agento says what may be wrong, such as another port, and goes on waiting: llama.cpp may first have to download its model.
