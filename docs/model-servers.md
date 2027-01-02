[Agento](../README.md) · [Documentation](../README.md#documentation)

# Model servers

Agento works with any server that has an OpenAI-compatible API. It asks the server who it is, and sets itself up accordingly:

| Server | Found by itself | Context | What you may have to do |
|---|---|---|---|
| [llama.cpp](llama-cpp.md) | [yes](llama-cpp.md#how-agento-finds-and-starts-it), and Agento can start it | what each slot has | start it with `--jinja` |
| [Ollama](#ollama) | on port 11434 | what the loaded model has | set the context |
| [LM Studio](#lm-studio), from 0.4 | on port 1234 | what the loaded model has | start its server, in the tab Developer or with `lms server start` |
| vLLM | no, [name its address](#a-server-on-another-computer) | `max_model_len` | start it with `--enable-auto-tool-choice` and a `--tool-call-parser` |
| others, such as LiteLLM or OpenRouter | no, name the address | as their list of models says, else 16384 is assumed | set `context` if Agento says that it assumes one |

**Tried with real models: only llama.cpp.** For the others there are only stand-ins so far, small programs that answer as the documentation and the source of these servers said in December 2026. No real one has carried out an order yet.

If the configuration names no `model`, Agento takes one that is loaded in Ollama or LM Studio, else one that can call tools, and never one for embeddings. It lets the server load it, which can take a while with a large one.

## Ollama

Ollama gives a model a context of only 4096 on a graphics card with less than 24 GB, and cuts off without a word what is longer. Agento says so at the start. Set 32k or more:

- in the Ollama app under Settings,
- or start the server with `OLLAMA_CONTEXT_LENGTH=32768 ollama serve`.
- On Linux it usually runs as a service: run `sudo systemctl edit ollama`, write the lines `[Service]` and `Environment="OLLAMA_CONTEXT_LENGTH=32768"`, then run `sudo systemctl restart ollama`.

## LM Studio

LM Studio gets told to load a model with a context of 32768 if none is loaded, and the model stays loaded until you unload it there. One that is loaded already stays as it is; if its context is below 16384, Agento says where to set it. The requests that LM Studio works on at once share the context, so Agento sends only as many as get 32768 tokens each, but always one.

## A server on another computer

It needs only the address:

```sh
agento --url http://192.168.0.20:8080/v1
```

A server on this computer or in a private network is reached directly, also if a proxy is set.

## A server on the internet

A server that needs a key goes into your own [configuration](configuration.md), with the name of the environment variable that holds it:

```toml
[[endpoint]]
url = "https://openrouter.ai/api/v1"
model = "qwen/qwen3-coder"
api_key_env = "OPENROUTER_API_KEY"
# [endpoint.headers]              # more headers for each request
# X-Title = "Agento"
```

- **Asked once:** Your order and files of your project go to that server. Before Agento sends anything to a server that is neither on this computer nor in a private network, it asks above the input: Enter allows the server, Esc does not. What you write meanwhile still goes to the talk or the order. An Enter in the first 0.7 seconds, or in a window too small to show the question, does not count, and Esc pauses the work then. After a no, `/server` alone asks once more. The answer goes under `[outside]` into your own configuration and counts for every project. `agento task` cannot ask; it stops and names the line to write.
- **Models that run elsewhere:** Agento also asks about a model that Ollama only hands on to its cloud. It cannot see that of other programs on this computer, such as LiteLLM.
- **Keys:** The key goes only to the server at the `url` of its entry. Agento does not follow a server that points to another address, does not write the key into its data, and keeps the variable out of the commands of the agents. `api_key` holds the key itself in place of the name of a variable.
- **Projects:** The `agento.toml` of a project may name a server, but no `api_key_env`, no headers and no permission. So a repository from someone else sends nothing to a server on the internet that you have not allowed. `agento doctor` points out an `api_key` in it.
- **Model and price:** If the server offers several models, name one: `model`, `--model` or `/model <name>`. Agento does not choose one by itself there, because each has its price. An order takes many requests, and Agento does not count what they cost.

## How much context Agento needs

What counts is the context per slot, which for llama.cpp is `-c` divided by `-np`.

| Context per slot | What it is enough for |
|---|---|
| 8k | small, clearly bounded tasks in a few files; tight for the overall plan of a large project. The result says [`Not guaranteed:`](result.md#not-guaranteed) |
| 16k | the same with some room to spare; strong models manage larger tasks but need many steps |
| **32k** | **recommended:** also tasks that have to read more than fits into the context at once |
| 64k and more | many files at once; this helps weaker models most |

If a server has less than 16384 tokens, Agento says so at the start, and how to set more.

Measured with `gpt-oss-20b` and `Qwen4-35B-A3B` on one task, not a whole order: to find ten bugs in a project of 3,000 lines, about 30,000 tokens. With 32k, `Qwen4-35B-A3B` fixed all ten and `gpt-oss-20b` four to six; with 8k it was five and at most two.

### What has to fit

The project may be much larger than the context, because every agent works only on its task. In addition it gets your order verbatim and the overall plan, both shortened if they fill more than about a sixth of the context.

The order itself has to fit, though: the planner and the testers of the final check read it whole, and their answers need room as well. If yours takes more than about half of the context, which at 32k is around 50,000 characters, Agento says so before it plans.

When the context gets tight during a task, Agento first removes old tool outputs, then old work steps; the task itself stays. Whatever the model needs again after that, it has to read anew; Agento tells it which files it has already written. This is why large tasks take longer with little context, and weaker models are more likely to miss something.

A single answer may fill at most a quarter of the context, or half for the planner and the final check. If a model goes around in circles while thinking, Agento ends that on llama.cpp: after an eighth of the context at the latest, or after a quarter for the planner and for those who judge the results of the final check. `--reasoning-budget` in the start command ends it earlier.

### When Agento cannot see the context

- **Without `-np`**, llama.cpp runs four slots that share one context. Agento gives each agent a quarter of it if it knows the start command or finds the server among the programs on this computer. If the server is on another computer or in a container, or a script of yours is its `start`, Agento cannot see that: use `-np` there, or set `context` to the share of one slot.
- **A server that names no context:** Agento assumes 16384 tokens and says so at the start. Set `context` in the [configuration](configuration.md) to what it really has. If that is less, some servers cut off the oldest part of a conversation without an error, the task first, and the agent goes on without knowing it.

## How many agents work

Agento asks llama.cpp for its slots and lets twice as many agents work, at least 2 and at most 8; with [several servers](#several-model-servers) all slots count together. `-np` in the start command gives more slots, for example `-np 2`; each slot then gets its share of `-c`.

A model that Agento finds on the computer and starts gets one slot with 32k of context. One of the two that `agento setup` offers gets [one or two such slots](llama-cpp.md#what-fits), by the memory of the graphics card. Where a single server has one slot, Agento says so at the start of `agento task` and when the final check begins, with what two slots bring (about 1.3 times the speed) and the flags for them: `-np 2` and twice the context, `-c 65536` for Agento's own default, if the memory is enough.

A server that names no slots, such as Ollama or vLLM, gets one request after the other until [`agento probe`](probe.md) has measured how many at once are worthwhile.

Commands such as builds and tests wait in a shared queue so that several agents do not overload the computer. The number of places depends on the cores and memory of Podman or Docker.

## Several model servers

If the configuration lists several servers, they work together, in the interface as well as with `agento task` and `agento run`:

```toml
[[endpoint]]
url = "http://127.0.0.1:8080/v1"      # this computer, llama.cpp

[[endpoint]]
url = "http://192.168.0.20:8000/v1"   # a second computer, for example with vLLM
```

- **The first is the main server.** It is the only one Agento searches for or starts itself, and the planner, the reviewer and the testers work on it. The others must already be running.
- **Roles:** If the model of the main server did not pass [the test](probe.md#how-well-the-model-works) for planning or reviewing and that of another server did, that role goes there. A server whose model did not pass for implementing gets no tasks, unless there is no other.
- **Which servers apply:** those of the project, otherwise those of your own configuration. `--url` selects a single one, with whatever the configuration says about it. What the project leaves open about a server that your own configuration knows too comes from there: the key and the headers in any case, and context, slots and tool mode unless the two name different models.
- **Start:** Work begins as soon as each server has answered or dropped out. A server that does not answer stays out for this run; in the interface, `/tools` asks it again and sets the tool mode of all servers while doing so.
- **Tasks:** Every task gets a server and stays with it, across its attempts too: that server has the start of its conversation in the cache. A new task goes to the first server in the list with a free slot; if all are busy, to the one with the fewest agents per slot.
- **Settings:** Tool mode, context and slots apply per server. `--tools` applies to all, `--model` and `--context` to the first. `/model` and `/server` switch the main server, `/save` writes all servers to the configuration, `/model keep` stores the model of the main server in your own configuration.
- **If a server fails** during the work, its agents wait for it, as with a single server. New tasks go to the others until it answers again. If it cannot be reached for 15 minutes while the main server answers, its tasks go on at another server, with their files and, where the tool mode is the same, with their conversation. It then gets no more tasks, and its slots no longer count for the number of agents, until you start Agento again or `/tools` asks the servers anew. Planning or reviewing that it did goes back to the main server in the same way, and the result says that the model there did not pass the test for it.
- **Without the main server**, the order stops and keeps its work. You continue it once that server is back.

## When the server makes trouble

**It stops answering, or the connection ends in the middle of an answer.** The agent waits up to 15 minutes for it and then repeats the same step. A server that Agento started itself is restarted in the process. If another program started it, for example a second Agento window that was closed, Agento starts it with the start command it knows, once nothing has listened there for ten seconds. Without a start command it only waits.

**It reports an error.** If the server reports an error (5xx), gets too many requests (408, 429), sends something unreadable or cuts an answer short with an error, for example because it cannot read a tool call of the model, the agent tries up to five times, with pauses of about 15 seconds in all. If the server rejects a request after that or right away, the agent shortens the conversation and asks again, because often it was too long.

**It refuses the key, the payment or the model** (401 to 404). No other request helps then: the order stops with the address of the server and that message, and keeps its work. You continue it once that is put right. A model that the server does not list is named already at the start, with those that it has; `agento doctor` and `agento setup` say it too.

## How the model calls tools

Agents work through tool calls. There are two modes, `tools` in the [configuration](configuration.md):

- `native`: the server delivers the tool calls. llama.cpp needs `--jinja` for that.
- `text` works with every server but took two to three times as long with Qwen 4 in a test.

**At the first contact** with a model, Agento lets it call one tool to see which of them works: natively, in the way an agent asks for it, and if that fails, as text. If it was as text, Agento says so and what to do. It remembers the answer, unless the model has only missed the native call: then it tries again at the next start. If the server needs more than two minutes for this, Agento works natively and does not wait for it again. A model from `agento setup` has shown it in the check there.

**After [`agento probe`](probe.md#what-agento-does-with-it)**, which measures this more thoroughly, the mode that worked there applies. `tools` in the configuration settles it.

If an answer came without a readable tool call, the agent demands one from the server the next time (`tool_choice`); if the server rejects that, it goes on without this requirement.

## When the server refuses a request

**A field of it.** Some servers refuse what others need, such as `max_tokens`, `stream_options` or `tool_choice`. If a server names such a field in its refusal, Agento asks again at once without it, or with `max_completion_tokens` in place of `max_tokens`. If that is refused too, because the model may not write as much in one reply as Agento allows, the request names no limit.

**The order of the messages.** The chat templates of some models refuse what others take: those of Mistral Small 3.2 and Ministral 3 a request in which the user speaks right after the output of a tool, those of Ministral 3 and Devstral 2 one with an empty reply of the model. Agento then asks again with a short message of the model (`[…]`) in that place. If the template still refuses, as that of Gemma 3 does in the mode `native`, set `tools = "text"`.

If the server takes the changed request, Agento sends it that way from then on, also after a restart, until `agento probe` has measured the model again.
