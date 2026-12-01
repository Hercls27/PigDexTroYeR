# VIctory AMD

A compatibility layer that runs Xbox Series (GDK) titles on Windows through D3D12.
This fork adds an optional PC FidelityFX Super Resolution 4 upscaling route, a frame-rate
limiter, and instrumentation for texture streaming and GPU timing.

[Português](#português) | [English](#english)

## English

### Requirements

- Windows 10/11 x64, a D3D12 GPU with shader model 6.6, 12 GB+ of VRAM, 32GB+ RAM recommended
- Rust stable (see `rust-toolchain.toml`) and the MSVC build tools
- A legally obtained dump of a supported title (its Xbox Series build folder)

### Build

```
cargo build --release -p victory
```

The program lands in `target\release\victory.exe`. Diagnostics (counters and per-pass
timing) is a separate profile:

```
cargo build --profile diag -p victory --features diagnostics
```

### Run

```
victory.exe play "C:\path\to\title.exe" --res 1440 --dlss off
```

`play <exe>` takes the title's executable; everything after it is optional. `run.ps1`
wraps the common profiles:

```
.\run.ps1 -Exe 'C:\path\to\title.exe' -Profile 4k -Upscaler native
.\run.ps1 -Exe 'C:\path\to\title.exe' -Profile 1080p -Upscaler fsr4 -Fsr4Dir 'C:\fsr'
```

| profile | scene -> picture |
|---|---|
| `4k` | 2560x1440 -> 3840x2160 |
| `1440` | 2560x1440 -> 2560x1440 (1:1) |
| `1080to1440` | 1920x1080 -> 2560x1440 |
| `1080p` | 1280x720 -> 1920x1080 |

`-Upscaler native` uses the title's own path. `-Upscaler fsr4` asks the PC FSR 4 route;
`-Fsr4Dir` points at the folder holding the FidelityFX upscaler DLLs, `-Unsigned` skips
the signature check for locally built DLLs.

### Resolution profiles (`tools\`)

One double-clickable launcher per resolution; each is a thin wrapper over `tools\play.ps1`,
which finds `target\release\victory.exe`, asks for the title executable if you did not pass
one, and forwards any extra argument to `victory play`:

| launcher | scene -> picture |
|---|---|
| `4k-nativo.cmd` / `4k-fsr4.cmd` | 2560x1440 -> 3840x2160 |
| `1440-nativo.cmd` / `1440-fsr4.cmd` | 2560x1440 (1:1) / 1706x960 -> 2560x1440 |
| `1080to1440-nativo.cmd` / `1080to1440-fsr4.cmd` | 1920x1080 / 1706x960 -> 2560x1440 |
| `1080p-nativo.cmd` / `1080p-fsr4.cmd` | 1280x720 -> 1920x1080 |

Drop the title's executable on a launcher, or pass it as the first argument, or set
`VICTORY_TITLE`. The `-fsr4` launchers need `VICTORY_FSR4_DIR` pointing at the folder with
the FidelityFX upscaler DLLs (`-Unsigned` for locally built ones).

> **Known issue (FSR 4).** The `*-fsr4` presets were tuned on **RDNA 2** (RX 6000), where
> FSR 4 has no hardware support and runs emulated: expect a large frame-time cost, and
> occasionally **rectangles of RGB noise inside the scene** (texture memory shown before its
> upload lands). It is worse at 1440p and 4K output, rarely seen at 1080p, and the `*-nativo`
> presets do not show it. Not fixed yet; the layer treats it as a known defect, not a feature
> of the upscaler.

> **You must supply the upscaler yourself.** The `*-fsr4` presets need a FidelityFX Super
> Resolution *upscaler* DLL, either the community-modified **4.1.1b** build or the official
> **4.1.2** one, pointed at by `VICTORY_FSR4_DIR` / `-Fsr4Dir`. **No DLL is shipped here and
> none will be added to this repository** (no files, no links): find your own copy from your
> own source. Without it the presets stop. With either version the artifact described above
> is still there.

> **Just want to try it?** Use the `*-nativo` presets. They need nothing else, and they are
> the ones without the artifact. `4k-nativo.cmd` is the heaviest, `1080p-nativo.cmd` the
> lightest; start from the lightest and climb if your GPU holds.

### Knobs

Every setting is a `--set KEY=VALUE` pair, for example `--set VICTORY_VRAM_BUDGET_MB=12000`.
The documented ones live in `docs/`.

### Layout

- `apps/victory` - command line and emulation core
- `crates/victory-gpu` - D3D12 host: draws, textures, pipelines, upscalers
- `crates/victory-hle` - the title-facing API layer
- `docs/`, `scripts/`, `tests/`

### Credits

This tree derives from the **VIctory** project (GPL-3.0), a compatibility layer for Xbox
Series titles on Windows. What this fork adds: the optional PC FSR 4 route, the frame-rate
limiter, and the resolution launchers in `tools/`. The original authors keep every right over
their work; nothing here removes or replaces their license.

### License

GPL-3.0, see `LICENSE`.

## Português

### Requisitos

- Windows 10/11 x64, GPU com D3D12 e shader model 6.6; 12 GB+ de VRAM, 32GB+ RAM recomendados
- Rust stable (ver `rust-toolchain.toml`) e as ferramentas de build da MSVC
- Um dump obtido legalmente de um título suportado (a pasta de build do Xbox Series dele)

### Compilar

```
cargo build --release -p victory
```

O programa fica em `target\release\victory.exe`. O perfil de diagnósticos (contadores e
tempos por passe) é separado:

```
cargo build --profile diag -p victory --features diagnostics
```

### Executar

```
victory.exe play "C:\caminho\title.exe" --res 1440 --dlss off
```

`play <exe>` recebe o executável do título; tudo o resto é opcional. O `run.ps1` encapsula
os perfis mais usados:

```
.\run.ps1 -Exe 'C:\caminho\title.exe' -Profile 4k -Upscaler native
.\run.ps1 -Exe 'C:\caminho\title.exe' -Profile 1080p -Upscaler fsr4 -Fsr4Dir 'C:\fsr'
```

| perfil | cena -> imagem |
|---|---|
| `4k` | 2560x1440 -> 3840x2160 |
| `1440` | 2560x1440 -> 2560x1440 (1:1) |
| `1080to1440` | 1920x1080 -> 2560x1440 |
| `1080p` | 1280x720 -> 1920x1080 |

`-Upscaler native` usa o caminho do próprio título. `-Upscaler fsr4` pede o FSR 4 de PC;
`-Fsr4Dir` aponta para a pasta com as DLLs do upscaler FidelityFX e `-Unsigned` pula a
verificação de assinatura para DLLs compiladas localmente.

### Perfis de resolução (`tools\`)

Um atalho de duplo clique por resolução; cada um é uma camada fina sobre `tools\play.ps1`,
que encontra o `target\release\victory.exe`, pede o executável do título se não lhe passares
um, e encaminha qualquer argumento extra para o `victory play`:

| atalho | cena -> imagem |
|---|---|
| `4k-nativo.cmd` / `4k-fsr4.cmd` | 2560x1440 -> 3840x2160 |
| `1440-nativo.cmd` / `1440-fsr4.cmd` | 2560x1440 (1:1) / 1706x960 -> 2560x1440 |
| `1080to1440-nativo.cmd` / `1080to1440-fsr4.cmd` | 1920x1080 / 1706x960 -> 2560x1440 |
| `1080p-nativo.cmd` / `1080p-fsr4.cmd` | 1280x720 -> 1920x1080 |

Arrasta o executável do título para cima de um atalho, ou passa-o como primeiro argumento,
ou define `VICTORY_TITLE`. Os atalhos `-fsr4` precisam de `VICTORY_FSR4_DIR` a apontar para a
pasta com as DLLs do upscaler FidelityFX (`-Unsigned` para DLLs compiladas localmente).

> **Problema conhecido (FSR 4).** Os presets `*-fsr4` foram moldados em **RDNA 2** (RX 6000),
> onde o FSR 4 não tem suporte de hardware e roda emulado: conta com um custo alto de tempo
> de frame e, por vezes, **retângulos de ruído RGB dentro da cena** (memória de textura
> mostrada antes de o upload chegar). Piora a 1440p e 4K de saída, raramente aparece a 1080p,
> e os presets `*-nativo` não o mostram. Ainda não está corrigido; a camada trata isto como
> defeito conhecido, não como comportamento do upscaler.

> **Você precisa fornecer o upscaler.** Os presets `*-fsr4` precisam de uma DLL de *upscaler*
> do FidelityFX Super Resolution — o build **4.1.1b** modificado pela comunidade ou o **4.1.2**
> oficial — apontada por `VICTORY_FSR4_DIR` / `-Fsr4Dir`. **Nenhuma DLL é distribuída aqui e
> nenhuma será adicionada a este repositório** (nem arquivo, nem link): encontre a sua própria
> cópia, na sua própria fonte. Sem ela os presets param. Com qualquer das duas versões o
> defeito descrito acima continua.

> **Só quer testar?** Use os presets `*-nativo`. Não precisam de mais nada e são os que não
> têm o defeito. O `4k-nativo.cmd` é o mais pesado, o `1080p-nativo.cmd` o mais leve; comece
> pelo mais leve e suba se a sua GPU aguentar.

### Ajustes

Cada ajuste é um par `--set CHAVE=VALOR`, por exemplo `--set VICTORY_VRAM_BUDGET_MB=12000`.
Os documentados ficam em `docs/`.

### Estrutura

- `apps/victory` — linha de comando e núcleo de emulação
- `crates/victory-gpu` — host D3D12: draws, texturas, pipelines, upscalers
- `crates/victory-hle` — a camada de API que o título vê
- `docs/`, `scripts/`, `tests/`

### Créditos

Esta árvore deriva do projeto **VIctory** (GPL-3.0), uma camada de compatibilidade para títulos
do Xbox Series no Windows. O que este fork acrescenta: a rota opcional de FSR 4 de PC, o
limitador de frame rate e os atalhos de resolução em `tools/`. Os autores originais mantêm
todos os direitos sobre o trabalho deles; nada aqui remove ou substitui a licença deles.

### Licença

GPL-3.0, ver `LICENSE`.
