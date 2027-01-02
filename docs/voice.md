[Agento](../README.md) · [Documentation](../README.md#documentation)

# Speak and listen

You can speak to Agento instead of typing, and Agento can read its questions to you. Both work alone or together, and both are off until you set them up.

**Not measured yet:** both have run only with artificial sound and with programs that stand in for the speech server and the voice. Nobody can say yet how well a real server understands you, or how long it takes. Read what stands in the input before you send it.

## Speak instead of typing

Ctrl+T opens the microphone, Ctrl+T or Enter closes it, and what you said stands in the input. Correct it if you like, then Enter sends it like typed text; nothing is sent by itself. Esc discards the recording. On Windows you can also hold Ctrl+T down while you speak and let it go at the end; in a terminal that does not say when a key is let go, the recording goes on until you press Ctrl+T or Enter.

### The speech server

For now, you start the server that writes the words down yourself: any with the interface `/v1/audio/transcriptions`. With llama.cpp, this should start one, but nobody has tried it yet:

```sh
llama-server -hf ggml-org/cohere-transcribe-2.0-nano-GGUF --port 8090
```

If your terminal does not find `llama-server`, write it with its whole path. The one from [`agento setup`](llama-cpp.md#set-it-up-with-agento-setup) is under `programs` in [Agento's data folder](working-copy.md#where-the-data-is). If no speech server is entered yet, Ctrl+T names the command with the path that Agento knows. In a window too small for that, all of it is in the log after the next key.

The server goes into your own [configuration](configuration.md):

```toml
[voice]
url = "http://127.0.0.1:8090/v1"
# model = "..."         # if the server has several
# api_key = "..."
```

Then start Agento again. It does not take this server for the model server, nor its port for one that it sets up. Nor does it start or offer a model with `transcribe` in its file name for the work. If the speech server runs on this computer, name it as `127.0.0.1` or `localhost`: by another name or address Agento may take it for the model server.

On Linux, recording needs `arecord` (package alsa-utils) or `parecord` (pulseaudio-utils). Over SSH Agento cannot reach your microphone; there a dictation program on your own computer can type for you.

### Who hears you

- **Only Ctrl+T opens the microphone.** As long as it is open, the line above the input says so: `● opening the microphone` until the first sound arrives, then `● listening` with the seconds and how loud it is.
- **Where it goes:** While you speak, the server gets what you have said so far piece by piece, cut at pauses. If it is not on this computer, the same line says where your voice goes, but Agento does not ask as for a [model server on the internet](model-servers.md#a-server-on-the-internet): the address in your own configuration counts as your permission. In a private network it is reached directly, also if a proxy is set.
- **What stays:** Agento keeps the recording in memory only, and it is gone once it has become text. What the server keeps is up to the server.
- **Projects:** A project must not contain `[voice]`, so that a repository from someone else cannot choose who hears you.

### Words that were misheard

The models are told that a program wrote the words down. In the [talk before the plan](talk.md) the model is to use the word you must have meant, or to ask. Later, the planner, the agents and the testers are to follow the plan where a word makes no sense, so that a misheard name does not count against the result.

## Let Agento read aloud

`/aloud on` gives Agento a voice, for when you are not looking at the screen, and `/aloud off` ends that. It says at once that it will read its questions to you, so you hear whether it works. From then on it reads:

- **what it asks** in the [talk before the plan](talk.md): what it says to your answer, then its question. If it does not ask an [earlier question](talk.md#answer-ask-back-correct) again, it says that this one stays open. After a spoken answer it says "One moment.", because the model needs a while.
- **how an order ends:** that it is finished and the final check passed, that it has ended but not everything is proven, or that it needs you. If you pause it yourself, Agento says nothing.
- **that you have to allow** a [server on the internet](model-servers.md#a-server-on-the-internet). Look at the screen then, because Enter alone allows it. No question of the talk is read before that.

### Several questions

If several questions are open, Agento reads one, waits for your answer and goes on to the next, so that a spoken "yes" answers exactly one. The screen shows all of them with your answers so far, in a small window at least the one that you hear, and the line above the input which one it is (`question 2 of 3`). Enter alone leaves the one question to the planner; if you leave all of them open, the work begins. The model gets all answers together after the last one. If Agento is closed before that, it begins with the first question again.

### Make it stop

Every key stops the voice, except an Enter right after your answer: that may be the same one, still held down. As long as Agento is speaking and for 0.7 seconds after, Enter, Esc and Ctrl+C do nothing else if the input is empty, so that whoever only wants quiet does not stop the work or begin it. As long as the microphone is open, Agento says nothing and catches up on it afterwards.

### What it reads, and in which voice

Blocks of code are left out. Of a link only the text is read, of a web address only the server, and of a longer path only the file name. After about 400 characters Agento says that the rest is on the screen.

Agento speaks German and English. Where a few words do not clearly show which of the two they are, it takes the language of your latest order that shows it, else English. The voices are those of your system; it downloads none:

- **Windows:** the voice chosen under `Settings › Time & language › Speech` if it speaks the language, else another one of that language. If there is none, Agento says so once, and you can add one there.
- **Linux:** your default voice of `speech-dispatcher`, which many desktops bring along for their screen reader. Agento starts it if it is not running.

The switch is `aloud = true` under `[voice]` in your own configuration; it needs no `url`. Over SSH Agento stays silent, because it would speak on the other computer. `agento task` and `agento run` do not speak.
