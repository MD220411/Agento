[Agento](../README.md) · [Documentation](../README.md#documentation)

# Measure your model

```sh
agento probe
```

measures in one to two minutes the model server that Agento would use, with the model it is serving right now, for example:

```
ok  Model server   http://127.0.0.1:8080/v1
ok  Model          Qwen4-35B-A3B-Q4_K_M, context 32768 per slot
ok  Tool calls     native: 3 of 3 trial calls valid
ok  Speed          first token after 2.69 s with a prompt of 2503 tokens (932 tokens/s read), then 67 tokens/s written
--  Slots          1 according to the server. For several agents at once start llama.cpp with `-np 2` or more.
```

- **Tool calls:** The model is to call a given tool three times, first as a tool call of the server (`native`) and, if that is not enough, as text (`text`). Native stays as long as it manages at least two of three or text does not manage more.
- **Speed:** how fast the model reads a prompt of filler text, a quarter of its context and at most a little over 2,000 words, and then writes, alone on the server. Every request starts differently so that no cache flatters the numbers.
- **Parallel:** 1, 2, 4 and 8 requests at once, three times each, until the throughput no longer rises noticeably. If the server names its slots, Agento measures only up to that number; otherwise the result is the number of slots. For a server with one slot, as above, this line is missing.

`--url` and `--model` select another server or another model. [Several servers](model-servers.md#several-model-servers) are measured one after the other. If the measurement fails on one, Agento measures the others anyway and then exits with an error.

## What Agento does with it

The result is stored in `probe.json` in Agento's data folder, per address and model. From the next start on, Agento takes from it:

- **The tool mode**, if the configuration names none: the one from the measurement of the model that the configuration names. If it names no model, the one from the latest measurement at the address; if that does not match the model the server is serving, Agento says so at startup. The mode is fixed before connecting and applies until `/model` or `/server` switches the main server. Before the first measurement, [the first contact](model-servers.md#how-the-model-calls-tools) decides.
- **The slots** from the measurement of the model the server is serving at that time, if neither the configuration nor the server names any. If there is no measurement for this model, Agento says so at startup.
- **The speed to compare with:** if the testers of the final check get under 70 % of the tokens per second that were measured for as many requests at once as the server has slots, Agento says so once per order.

The measurement writes nothing to `agento.toml`, and neither does `/save`. `agento doctor` shows how old it is.

## Good to know

- If no server is running, `agento probe` starts it the way `agento task` would and stops it again afterwards.
- If llama.cpp is working for someone else at the moment, for example for agents in another window, the measurement waits up to 30 seconds and then aborts without saving anything. Measured alongside other work, the numbers would be wrong.
- If the model calls tools reliably in neither mode, `agento probe` exits with an error; the measurement is saved anyway.

## How well the model works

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

A model passes for a role with at least half of its cases right. With [several servers](model-servers.md#several-model-servers), Agento gives a role that a model did not pass to one that did. If there is none, the model works all the same, and the result says [`Not guaranteed:`](result.md#not-guaranteed). There is no test for the testers. The result shows whether a model is roughly up to a role; for ranking models of similar quality there are too few probes. For what a model does with whole projects, see [What we measured](measurements.md).
