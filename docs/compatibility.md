# Compatibility limits

This page lists native support limits and missing or inactive features
compared with strudel.cc.
Studio's reference describes each call and its limits.

## Native support with limits

| Feature | Limit |
| --- | --- |
| KabelSalat graphs | Graphs run natively with `K`, `worklet`, `S` and `audioin`. Custom JS ugens (`registerUgen`) and inline widgets are not supported, and graphs have bounded resource limits. See [KabelSalat graphs](kabelsalat.md) for details. |
| Csound | Native instruments are supported. Requires double-precision Csound 6.18 or later 6.x. One-shot commands require `--allow-csound`. Studio enables native orchestras at startup. Audio uses the host sample rate, stereo output and `ksmps=1`. See [Csound](csound.md) for loading, instruments and routing. |
| `mousex`, `mouseX`, `mousey`, `mouseY` | Follow the mouse over the terminal in Studio, from 0 to 1. Elsewhere and in exports they return 0. |
| `keyDown`, `_keyDown`, `whenKey` | Follow held terminal keys in Studio when playback is running (terminals without key-release reporting use a short hold window). Elsewhere and in exports they return `false`. |
| Dynamic `import()` | `await import('https://...')` runs classic scripts as setup code and evaluates ES modules to return their named and default exports. Relative `./...` imports require an explicit local root grant and stay confined to that directory. See [Script imports](studio.md#script-imports). |
| `loadSoundfont`, `.soundfont()` | Parse and play custom SoundFont 2 (`.sf2`) files natively using the same source access policy as `samples()`, in addition to built-in `gm_*` banks. |
| `.onSchedule()`, `.onTrigger()`, `.onTriggerTime()` | Run JavaScript callbacks on the host thread under a strict per-hook time budget with side effects disabled. Pass `true` as the second argument to `.onSchedule()` / `.onTrigger()` to suppress local audio. |
| `.mqtt()`, `.robot()`, `motor`, `move`, `topic` | Publish MQTT 3.1.1 QoS 0 messages over `mqtt://`, `tcp://`, and `ws://`. Loopback brokers are permitted by default; other IP literals require `--allow-mqtt-host <IP>`. Hostnames other than `localhost` and TLS schemes are refused. |
| `.superdirt()`, `.sdbus()` | Send SuperDirt `/dirt/play` onsets and mid-note `/c_set` control bus updates over UDP OSC. Loopback hosts are permitted by default. Other IP literals require `--allow-osc-host <IP>`. |
| `timeStretch` | A Rustel-only control that changes sample duration and keeps pitch. Use a positive ratio up to `16`. Values below `0.0625` use `0.0625`. The output rounds to the nearest frame and keeps at least one frame. |
| `websocket(url)` | Reads live JSON messages over `ws://` through a host-mediated RFC 6455 client. All connections are off by default and require `--allow-websocket <URL>` or a grant in Studio Settings. Offline bounces never open sockets. |
| `tidal`, `initTidal` | Native bounded Haskell/Tidal frontend supporting `d1`..`d16` and `p "name"` lanes, `do` blocks, `let` and `where` bindings, `if`/`then`/`else`, tuples, list cons and concat (`:`, `++`), negative arguments, backtick infix application, curried application, lambdas, operator sections, lists, mini-notation source offsets, plugin calls with their parameters (`vst "ott" "depth" 0.6`), type annotations and signatures such as `:: Pattern Double`, which are read and skipped, and Tidal combination operators (`$`, `&`, `.`, `#`, `>`, `+`, `-`, `*`, `/`, `|+`, `+|`, `|+|`, `||+` and the same for `-`, `*`, `/`, `%`, `**`, `<`, `>`, `~>`, `<~`, `<$>`, and `%` for ratios such as `1%8`). General Haskell features such as type classes and pattern matching are not supported. A `.tidal` file is one Tidal program with no wrapper. In Studio, Scene ▸ Language ▸ Tidal renames a scene to `.tidal`. |
| `mondo`, `mondolang`, `mondi` | Native bounded Mondo frontend supporting `[]`, `<>`, `{}` sequences, `,`/`$` stacks, `|` choices, infix operators (`*`, `/`, `:`, `!`, `@`, `%`, `?`, `+`, `-`, `..`, `&`), `#` pipes (a name that is only a pattern method, such as `sc`, is called on the piped pattern), leading `#` lambdas, Lisp forms (`fn`, `let`, `def`, `match`, `if`), patterned function application, and live source offsets. As upstream, a `$` lane cannot be muted or soloed: `_$:` and `S$:` are Strudel labels, not Mondo syntax. A `.mondo` file is one Mondo program with no wrapper; in Studio, Scene ▸ Language ▸ Mondo renames a scene to `.mondo`. |

## Unsupported features

| Feature | Limit |
| --- | --- |
| Browser DOM | There is no `document`. Raw DOM calls fail. `slider()` and `sliderWithID()` work natively in Studio without a browser DOM. |

## Accepted without native support

These names remain available, but the named feature is inactive.

| Names | Native behavior |
| --- | --- |
| `.dough()` | Returns the pattern unchanged. It does not switch to the dough synth engine. |
| `addEventListener`, `removeEventListener` | Accept the call. Rustel has no browser events, and the listener is never called. |
| `fontFamily`, `fontSize` | Do not change Studio's appearance. |
| Hydra browser features | Screen, stream and canvas sources and custom GLSL functions do nothing. `setResolution()` and `update` / `afterUpdate` render-loop hooks run natively. See [Visuals](hydra.md#what-a-score-cannot-do-here). |
| Phone motion and orientation sensors and other browser-only globals | Accepted so shared scores still run, with a one-time `[warn] <name> is not supported in rustel` log. Stand-in globals and motion signals (`accX`, `oriA`, `gravX`, `rotX` and similar) return `silence`. |
