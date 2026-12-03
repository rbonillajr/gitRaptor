---
id: DS-US-WTL-013
title: "Dev Spec — US-WTL-013: raptor new --agent claude crea el worktree, deja la skill disponible y lanza Claude Code con la tarea"
type: dev-spec
status: spec-ready
created: 2026-12-02
updated: 2026-12-02
story: US-WTL-013
feature: worktree-lifecycle
domain: GRP
scope: backend
frontend_surface: false
stack: rust
profile: backend-service
tooling: [cargo]
author: nassa-architect:architect
blocked_by: [US-WTL-001, US-MCP-020]
related:
  context: ../context.md
  story: ../user-stories/US-WTL-013-lanzar-agente-e-instalar-skill.md
  stories: [US-WTL-013, US-WTL-001, US-MCP-019, US-MCP-020, US-MCP-021, US-MCP-022, US-CKP-018, US-WTL-004]
  rules: [BR-WTL-004, BR-WTL-005, BR-WTL-016]
  adrs: [ADR-GRD-007, ADR-GRP-005, ADR-GRP-012, ADR-MCP-001, ADR-GRP-016]
  nfrs: [NFR-01, NFR-02]
  api_spec: null
  design_spec: null
  contracts: [./US-WTL-001-dev-spec.md, ../../mcp/dev-specs/US-MCP-020-dev-spec.md, ../../mcp/dev-specs/US-MCP-019-dev-spec.md]
must_read:
  - ../user-stories/US-WTL-013-lanzar-agente-e-instalar-skill.md
  - ../context.md
  - ./US-WTL-001-dev-spec.md
  - ../../mcp/dev-specs/US-MCP-020-dev-spec.md
  - ../../mcp/dev-specs/US-MCP-019-dev-spec.md
  - ../../../../architecture/decisions/ADR-GRD-007-acciones-reservadas-excepcion.md
  - ../../../../architecture/decisions/ADR-GRP-005-forma-motor-proceso-segundo-plano.md
  - ../../../../architecture/decisions/ADR-GRP-012-deteccion-sesiones-claude-code.md
  - ../../../../architecture/decisions/ADR-MCP-001-servidor-mcp-cliente-daemon.md
  - ../../../../architecture/decisions/ADR-GRP-016-extension-registro-capacidades.md
  - ../../../../architecture/extender-sin-archivos-compartidos.md
  - ../../../../architecture/xplat-pendientes.md
  - ../../../../../AGENTS.md
  - ../../../../../crates/core/src/channel/authz.rs
  - ../../../../../crates/core/src/channel/conn.rs
  - ../../../../../crates/core/src/profile/fsperm.rs
  - ../../../../../crates/core/src/profile/dirs.rs
  - ../../../../../crates/api/src/methods/mod.rs
  - ../../../../../crates/api/src/methods/registration.rs
  - ../../../../../apps/cli/src/mcp.rs
  - ../../../../../apps/cli/src/restricted.rs
  - ../../../../../apps/cli/src/main.rs
  - ../../../../../apps/cli/tests/channel_process.rs
  - ../../../../../apps/cli/tests/ts_grp_010_agent_cli.rs
evidence:
  - code.claude.com://docs/en/worktrees#what-worktrees-share-with-the-main-checkout
  - code.claude.com://docs/en/skills#load-skills-from-a-directory-outside-the-project
  - code.claude.com://docs/en/permissions#additional-directories-grant-file-access-not-configuration
lineage:
  supersedes: []
  superseded_by: []
  migration_adr: null
  migration_guide: null
constitution_gates: []
validation:
  must_read_resolved: true
  gaps_blocking: 2
  ready_to_implement: true
  blocked_tasks: [T003, T004, T006, T007, T008]
  gaps_release: 3
  ready_to_release: false
tags: [worktree-lifecycle, raptor-new, lanzar-agente, skill, reservado, nfr-02, privacidad, add-dir]
---

# DS-US-WTL-013 · `raptor new --agent claude` crea el worktree, deja la skill disponible y lanza Claude Code

## Contexto rápido

Al terminar, el desarrollador escribe `raptor new feat-login --agent claude -- "añade el login"` y en esa misma terminal queda trabajando Claude Code en el worktree nuevo, con la tarea y con la skill de GitRaptor cargada, sin haber escrito nada en el worktree. Un agente que pide lo mismo, por la CLI, por JSON-RPC o por el MCP, recibe un rechazo auditado y no se crea nada. Hoy no se puede: `raptor new` (US-WTL-001) crea el worktree y se detiene, y la skill solo existe como texto que `raptor agent guide` imprime (US-MCP-020).

Para eso, cuatro piezas: un método reservado del daemon que autoriza el lanzamiento **antes** de crear nada; la copia de la skill en el perfil de GitRaptor, que Claude Code carga con `--add-dir`; el lanzador de la CLI, que valida el binario y la tarea y se reemplaza por `claude`; y la opción `--agent` de `raptor new`. La creación del worktree, la semilla y la copia son de [DS-US-WTL-001](./US-WTL-001-dev-spec.md) y no se tocan.

| Término | Qué es aquí |
|---|---|
| Lanzamiento | Ejecutar `claude` una vez, en el worktree recién creado, a petición del desarrollador (BR-WTL-004, BRD § 6.4) |
| Permiso de lanzamiento | Estado de una conexión al daemon tras un `launch.begin` aceptado. Vale una sola vez y muere con la conexión |
| Caché de la skill | `<data>/agent-skill/v<N>-<h12>/.claude/skills/gitraptor/SKILL.md` en el perfil de GitRaptor, con los bytes exactos de `skill_file()` (DS-US-MCP-020); `h12` son los 12 primeros hex de su SHA-256. Carpeta por contenido: nada más vive en ella |
| `--add-dir` | Opción de Claude Code que carga las skills de `<dir>/.claude/skills/` en esa sesión y da acceso de archivos a `<dir>` |
| Lectura a través | Claude Code ≥ 2.1.277: en un worktree sin carpeta `.claude/skills` en su raíz, carga las skills de proyecto del checkout principal |
| Tarea | El texto tras `--`. Solo viaja en el argv de `raptor` y en el de `claude` |
| `<data>` | `ProfileDirs::data` (`crates/core/src/profile/dirs.rs`) |
| `NewCmd` | El `Cmd` de `apps/cli/src/commands/new.rs`, que crea DS-US-WTL-001 T010 y esta spec amplía (T006) |
| `LaunchPlan` | El lanzador de la CLI: `apps/cli/src/launch.rs`, con `validate_task`, `resolve_claude`, `launch_argv`, `manual_command` y `run` (T005) |
| `SkillCache` | El módulo `crates/core/src/agent_skill.rs`: `ensure_current` y `visible_copy` (T003) |
| `CreateWorktreeArm` · `Executor` | El brazo de `create-worktree` (DS-US-MCP-019, ampliado por DS-US-WTL-001) y el ejecutor de operaciones del daemon que lo corre. Aquí no cambian |
| `AgentMatcher` | El clasificador de ejecutables de agente de `crates/core/src/channel/authz.rs` (existente) |

Sin `architecture-constitution.md` en la cascada: rigen [AGENTS.md](../../../../../AGENTS.md) y los ADR de `must_read` (argv fijo y sin shell, NFR-02; cero pérdida de datos, NFR-01; comandos reservados, ADR-GRP-005 § 6 y ADR-GRD-007). Ninguna tarea los viola.

---

## 📋 Índice

> **Para aprobar:** [Contexto rápido](#contexto-rápido) · [Decisiones](#decisiones-validadas) · [⚠️ Gaps](#gaps-y-violaciones-de-la-constitución) · [🔭 La forma](#la-forma) · [El trabajo de un vistazo](#el-trabajo-de-un-vistazo).
> **Para implementar:** [🚀 Plan](#plan-de-implementación), en orden. Las secciones `_(ref)_` se abren desde la tarea que las cita.

| Sección | Propósito |
|---------|-----------|
| [Contexto rápido](#contexto-rápido) | Qué se construye y el glosario |
| [Decisiones validadas](#decisiones-validadas) | D1 a D12: los seis puntos abiertos de la ficha y el resto |
| [⚠️ Gaps y violaciones de la constitución](#gaps-y-violaciones-de-la-constitución) | Qué impide empezar o liberar |
| [🔭 La forma](#la-forma) | Piezas y flujo |
| [🚀 Plan de implementación](#plan-de-implementación) | T001…T008, en orden |
| ↳ [El trabajo de un vistazo](#el-trabajo-de-un-vistazo) | Tareas en tabla y su orden |
| [Estructura de ficheros](#estructura-de-ficheros) _(ref)_ | Árbol anotado |
| [Contratos compartidos](#contratos-compartidos) _(ref)_ | Tipos, argv, textos, firmas |
| [Contrato de API](#contrato-de-api) _(ref)_ | Métodos del canal, errores, CLI, números |
| [Modelo de datos](#modelo-de-datos) _(ref)_ | La caché de la skill |
| [Estrategia de pruebas y cobertura](#estrategia-de-pruebas-y-cobertura) _(ref)_ | Escenario → prueba, certificación |
| [Gate de seguridad](#gate-de-seguridad) | NFR-02, privacidad, reservado |
| [Fuera de alcance](#fuera-de-alcance) | Lo que esta entrega no toca |
| [Enmiendas que implica](#enmiendas-que-implica) | Cambios a otros documentos: los del Arquitecto, aplicados; los del PO, en paralelo |
| [Notas del autor](#notas-del-autor) _(ref)_ | Lo que no bloquea |

---

## Decisiones validadas

Todas son **Decisión del orquestador (2026-12-02), validada por Arquitecto**, salvo lo que ya fijan ADR-GRD-007 (Enmienda 2026-11-10: `raptor new … --agent claude` es reservado, no relaja, sin ventana D5), DS-US-WTL-001 (creación, semilla, copia, perfil `mcp` en la CLI) y DS-US-MCP-020 (texto de la skill, marca D4, `skill_file()`), que se citan y no se redeciden. D1 a D6 cierran los seis puntos abiertos de la ficha, en su orden. Los ajustes de la revisión de seguridad (H-01, M-01 a M-03, L-01 a L-04, I-01) están **validados por security-review (2026-12-02)**; cada fila o tarea que cambiaron cita su id, y la tabla del [Gate de seguridad](#gate-de-seguridad) los recoge.

| # | Decisión | Por qué / descartado |
|---|---|---|
| D1 | **(1) Quién deja la skill en M3: el daemon, en el perfil, no en el worktree.** Dentro de `launch.prepare`, el daemon asegura la caché `<data>/agent-skill/v<N>-<h12>/.claude/skills/gitraptor/SKILL.md` con los bytes exactos de `gitraptor_api::skill_file()` (la marca D4 de DS-US-MCP-020 va dentro) y devuelve esa carpeta `v<N>-<h12>` (`N` = `GUIDE_VERSION`, `h12` = 12 primeros hex del SHA-256 de `skill_file()`). La CLI la pasa a Claude Code con `--add-dir`. Ni `raptor agent guide` (solo imprime, DS-US-MCP-020 D9) ni el instalador de US-MCP-021 (M4; escribe en archivos del repo con transacción y retirada) sirven en M3 | El instalador por worktree que suponía la ficha choca con un hecho de Claude Code comprobado el 2026-12-02 en su documentación (`evidence`): un worktree con carpeta `.claude/skills` propia **solo carga esa copia**, así que crearla para nuestra skill apaga la lectura a través y el agente pierde las skills sin versionar del checkout principal del desarrollador. Fuera del worktree no hay nada que commitear, nada que ensombrecer ni nada que retirar (NFR-01). Coste aceptado: la skill vale para la sesión lanzada, no para una sesión que el desarrollador abra a mano después; lo durable es commitearla con `raptor configure-agents` (US-MCP-021, M4), y entonces `raptor new` ya no añade nada (D12). Puerta de dos sentidos: si Claude Code cambia, escribir en el worktree se añade sin tocar el contrato |
| D2 | **(3) Dónde se escribe y cómo no la commitea el agente: en `<data>`, fuera de todo repo, y se protege el árbol entero, no solo `SKILL.md`.** `--add-dir` carga todo lo que haya en `<dir>/.claude/` (skills hermanas, comandos, subagentes), así que la carpeta vale solo si su árbol es exactamente `{.claude/skills/gitraptor/SKILL.md}`. En cada `launch.prepare` el daemon: (a) da por buena la carpeta de contenido `v<N>-<h12>` solo si ese es todo su árbol, ningún componente es un enlace (`symlink_metadata` por componente), todo es del uid del daemon, los bytes son los de `skill_file()` y `canonicalize(dir) == dir`; (b) si no, la reconstruye entera en `agent-skill/.tmp-<aleatorio>` (`create_dir` por nivel con `0700`, nunca `create_dir_all`, sin seguir enlaces), pone permisos (archivo `0400`, carpetas `0500`) y la renombra de forma atómica a `v<N>-<h12>`; (c) borra todo lo demás de `agent-skill/` sin seguir enlaces; (d) ante cualquier fallo responde `Unavailable` y el agente arranca sin skill (T003). **Validada por security-review (2026-12-02), H-01** | Descartados: **`$GIT_COMMON_DIR/info/exclude`** (Git lo comparte entre todos los worktrees del repo: ocultaría también la skill que el desarrollador copie en su checkout principal para commitearla, y `git add .claude/` la saltaría sin avisar); **`config.worktree` con `core.excludesFile`** (exige activar `extensions.worktreeConfig`, que cambia el formato del repo para todas las herramientas); **un `.gitignore` con `*` dentro de `.claude/skills/gitraptor/`** (funciona contra el commit, pero sigue creando `.claude/skills` y ensombrece las skills del principal, D1). **Riesgo residual**: `--add-dir` da al agente acceso de archivos a esa carpeta; con `chmod` desde su shell puede editar la skill o plantar archivos al lado. Solo queda la carrera hasta el siguiente lanzamiento, que reconstruye el árbol entero; mientras tanto afecta a las sesiones ya lanzadas con esa carpeta (Claude Code relee en caliente las skills de `--add-dir`, según su documentación; G4 lo certifica y, si se confirma, la copia pasa a ser por lanzamiento). Es la clase del riesgo I-01 de ADR-MCP-001 § 9 (un agente con shell edita `CLAUDE.md`), y se acepta igual |
| D3 | **(2) «Quitar la skill»: no hay orden, porque no hay nada en el worktree.** El escenario 7 se verifica como invariante: el worktree tras lanzar es idéntico, archivo a archivo e incluidos los ignorados, al que deja `raptor new` sin `--agent`. La caché del perfil no es del worktree ni del repo; se poda sola (D2) y se va con el perfil | Una orden de retirada para un archivo que no existe sería superficie sin uso. Lo que el escenario protege (el worktree queda como estaba) se cumple siempre. El PO confirma la lectura del escenario (G3) |
| D4 | **(4) Cómo se lanza: la CLI se reemplaza por `claude` (`exec`) en Unix, en la misma terminal.** `std::os::unix::process::CommandExt::exec` con la ruta canónica, el argv de D8 y cwd en el worktree que devuelve el daemon. El entorno se hereda salvo `GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE`, `GIT_COMMON_DIR`, `GIT_OBJECT_DIRECTORY`, `GITRAPTOR_AGENT_EXECUTABLES` y `GITRAPTOR_PROFILE_DIR`, que se quitan, y `PWD`, que pasa a ser el worktree (security-review L-03: un `GIT_DIR` heredado haría que el agente escribiera en otro repo). Antes, la CLI cierra su conexión con el daemon. Si `exec` vuelve, es que no arrancó. **En Windows, en el MVP, no se lanza nada**: se imprime `launch.manual` hasta validar ACL del binario, `SetConsoleCtrlHandler` y el límite de 32 767 unidades UTF-16 de la línea de órdenes (G5; security-review M-03) | **Un solo lanzamiento por construcción**: tras `exec` no queda ningún proceso de GitRaptor que pueda relanzar ni enviar otro prompt (escenario 5, BRD § 6.4). Claude Code recibe la terminal directamente (señales, tamaño, modo crudo) y el código de salida es el suyo. Descartados: **hijo en primer plano también en Unix** (deja a `raptor` de padre, obliga a reenviar señales y no aporta nada); **abrir otra terminal o una pestaña de Orca** (depende de la aplicación de terminal y de automatizarla con `osascript` o equivalentes, que son justo los vectores no cubiertos de ADR-GRD-007 § 2; queda para la app de escritorio) |
| D5 | **(5) Privacidad de la tarea: solo viaja en dos argv.** La tarea entra por el argv de `raptor` y sale por el argv de `claude`. Nunca va al daemon (ningún método tiene un campo para ella), ni a la auditoría, al log, al oplog, a stdout, a stderr ni a un archivo. Los mensajes de error de la validación no la citan, y la orden para lanzar a mano no la incluye. **Riesgo aceptado**: mientras dura la sesión, la tarea está en la tabla de procesos como argumento de `claude`. Un proceso del mismo usuario ya puede leer esa tarea en la transcripción que Claude Code guarda en `~/.claude/projects`, así que exponerla en el argv no le da nada nuevo. La lectura desde otro usuario se verifica en la certificación (G4). El detector de GitRaptor no lee más allá de `argv[1]` (ADR-GRP-012, § Privacidad) | Claude Code solo acepta el prompt inicial de una sesión interactiva como argumento posicional. Descartados: **un archivo con la tarea y un prompt corto que lo nombre** (la tarea queda en disco y nadie la borra después del `exec`); **por stdin** (con stdin redirigido Claude Code no abre la sesión interactiva); **por una variable de entorno** (Claude Code no la lee, y el entorno lo puede leer el mismo usuario) |
| D6 | **(6) Codex: se crea el worktree y se imprime la orden, sin la tarea.** Texto en/es en [Contratos compartidos](#contratos-compartidos) (`launch.codex`). En Unix: `cd '<ruta>' && codex`; en Windows: `Set-Location -LiteralPath '<ruta>'; codex`. La ruta va entre comillas simples, escapadas, y saneada como en `mcp::shown_command`. No se deja ninguna skill: la de GitRaptor es de Claude Code (D2) | `codex "<prompt>"` existe, pero repetir la tarea en la salida contradice D5. El desarrollador la pega en la sesión |
| D7 | **Quién puede lanzar: un método reservado que corre antes de crear nada, para todo `--agent`.** `launch.begin {repo_id, agent}` se declara `reserved: true, mcp: false` y el daemon lo sirve con `Conn::reserved` (`crates/core/src/channel/conn.rs`): MCP → `not-available-to-mcp`; agente en la ascendencia, sin terminal de control o descendiente del daemon → `check_reserved` (`crates/core/src/channel/authz.rs`, ADR-GRP-005 § 6, puntos 1 a 3); toda petición queda auditada. Aceptado, la conexión guarda el permiso. Después, `raptor new` sigue el flujo de DS-US-WTL-001 por la misma conexión; el daemon anota en el permiso el worktree que `create-worktree` cree en ella. `launch.prepare {}` vuelve a comprobar con `Conn::reserved` (auditado también cuando se acepta, con el `repo_id`; security-review L-01), consume el permiso y responde con la ruta y la rama de ese worktree. El permiso no viaja: no hay token | Así el escenario 2 se cumple entero: el rechazo llega antes de la semilla, de la rama y de la carpeta. La CLI no decide nada (una CLI modificada por el agente solo puede saltarse su propia comprobación, no la del daemon). Reservar también `--agent codex`, que no lanza nada, evita que un agente consiga por esa vía una orden impresa para lanzar otro agente y deja una sola regla. La ruta de lanzamiento la da el daemon, nunca la CLI, así que no se puede apuntar a otro worktree. Sin token porque el permiso y su uso están en la misma conexión, cuya identidad el kernel ya verificó (como el Cockpit en la Enmienda 2026-10-04 de ADR-GRD-007) |
| D8 | **Qué binario y con qué argv.** El `claude` del `PATH` del desarrollador, con las reglas de `find_claude` (`apps/cli/src/mcp.rs`): solo carpetas absolutas, archivo regular canonicalizado y sin escritura para el grupo ni para otros. Además (security-review M-02): el archivo canónico es del uid del usuario o de root, **ninguna carpeta antecesora** de la ruta canónica es escribible por el grupo ni por otros, y `AgentMatcher::default().classify(<ruta canónica>)` da `ExeClass::ClaudeCode` (`authz.rs`). `launch.starting` muestra la ruta resuelta. Argv fijo, en este orden: `["--add-dir", <carpeta de la caché>, "--", <tarea>]`; sin skill, sin las dos primeras; sin tarea, sin las dos últimas. Nunca shell, nunca una cadena concatenada | `AgentMatcher` **reconoce** el binario, no garantiza su integridad: `classify` acepta cualquier archivo llamado `claude`. Sirve para que S1 lo muestre en la flota (escenario 1). La integridad la acotan el propietario y las carpetas no escribibles por otros. **Riesgos aceptados y documentados**, todos del mismo usuario: un `PATH` o un `.zshrc` que antepone otra carpeta; el segundo salto del `#!/usr/bin/env node` de la instalación por npm (`env` busca `node` en el `PATH`); y un script llamado `claude` en una carpeta que el usuario puede escribir. Un proceso con el uid del usuario ya puede hacer todo eso sin GitRaptor (fuera del modelo de amenazas, como en ADR-GRP-012, Enmienda 2026-10-28). `--add-dir` acepta varias carpetas, así que `--` cierra sus valores y evita que la tarea cuente como una carpeta. Que Claude Code lo interprete así se certifica con la versión instalada (G4) |
| D9 | **Validación de la tarea, en la CLI y antes de llamar al daemon**: exactamente un argumento tras `--` (más de uno → «pon la tarea entre comillas»); UTF-8; como mucho 16 KiB; no empieza por `-` (Claude Code la leería como una opción, p. ej. `--dangerously-skip-permissions`); el mensaje dice cómo reformularla (`launch.task.leading-dash`, petición del PO). Una tarea vacía o ausente lanza Claude Code sin prompt. Solo se admite con `--agent` | El `-` inicial es el único caso en que la tarea cambia el comportamiento del binario en lugar de ser texto. Se rechaza aunque `--` lo cierre, como defensa en profundidad hasta certificar G4 (a) (security-review L-04). Un NUL no puede llegar: el argv del SO es una lista de cadenas C. Una `/` inicial no se rechaza: como mucho invoca una orden de barra de Claude Code dentro de la sesión, que es lo que el desarrollador escribió y no cambia los permisos del binario (⚠️ **ASSUMPTION**, G4 lo comprueba). El límite deja margen sobre `ARG_MAX` en todas las plataformas |
| D10 | **Repetir el lanzamiento en un worktree que ya existe no lanza nada.** Si `create-worktree` responde `branch-checked-out` (DS-US-WTL-001 D3), la CLI no crea, no prepara ni lanza: dice que GitRaptor solo lanza un agente al crear el worktree e imprime la orden para abrirlo a mano en `data.worktree` (`launch.existing`). El escenario 6 se verifica en la caché: un segundo lanzamiento, en otro worktree nuevo, no reescribe la skill | BRD § 6.4 dice «una sola vez, al crear su worktree». Lanzar en un worktree existente sería otra capacidad, que pide enmendar el BRD; el PO confirma la lectura (G3) |
| D11 | **Fuera del MCP y fuera de `--json`.** Ninguna herramienta nueva: `launch.*` lleva `mcp: false` y el MCP no cambia (BR-WTL-016: es una acción reservada, no estado vivo para el agente). `--agent` choca con `--json` en `clap`: tras `exec` no hay sobre que escribir, y `--json` es la salida de los agentes y los scripts, que no pueden lanzar. El botón «Nuevo agente» de la app queda fuera (pide decidir cómo abrir una terminal desde la app) | Coherente con ADR-MCP-001 (Enmienda 2026-11-10, punto A: todo comando reservado queda fuera del MCP) |
| D12 | **Una sola copia visible de la skill.** El daemon no pasa `--add-dir` si el worktree ya tiene `.claude/skills/gitraptor/SKILL.md`, versionada o no, o si el worktree no tiene carpeta `.claude/skills` y el checkout principal sí tiene `.claude/skills/gitraptor/SKILL.md`, porque Claude Code lee esa por la lectura a través. Si la copia del repo tiene una marca D4 más vieja que `GUIDE_VERSION` o no la tiene, la CLI lo avisa con la receta de copia de DS-US-MCP-020 | Dos skills con el mismo nombre en una sesión tienen un comportamiento que Claude Code no documenta. La copia del repo es la que versiona el equipo (P-MCP-33). No se reescribe nada del repo: eso es de US-MCP-021/022 |

---

## ⚠️ Gaps y violaciones de la constitución

| ID | Qué falta | Severidad | Alcance | Acción | Owner |
|----|-----------|-----------|---------|--------|-------|
| G1 | **DS-US-WTL-001 en `main`** (`raptor new`, `apps/cli/src/commands/new.rs` y `apps/cli/src/new.rs`) con su base, DS-US-MCP-019 (`create-worktree` y `created`). Hoy no existen (`apps/cli/src/commands/` sin `new.rs`; `crates/core/src/executor/ops/` sin `create_worktree.rs`; DS-US-MCP-019 en curso en `feat/US-MCP-019-create-worktree`, comprobado el 2026-12-02). La spec sí está: DS-US-WTL-001 en `main` con `status: spec-ready` (comprobado el 2026-12-02); falta su código. Bloquea solo T006, no el arranque de la DS | Bloqueante | T006 | Mezclar el código de DS-US-WTL-001 antes de T006 | Orquestador |
| G2 | **El código de DS-US-MCP-020 en `main`**: `skill_file()`, `parse_mark`, `GUIDE_VERSION` y `SKILL_RELATIVE_PATH` (`crates/api/src/mcp_view/agent_guide.rs`, que no existe en `origin/main` el 2026-12-02). La spec sí está: DS-US-MCP-020 en `main` con `status: spec-ready` (comprobado el 2026-12-02). Bloquea solo T003, no el arranque de la DS | Bloqueante | T003 | Mezclar DS-US-MCP-020 (T001 a T006) antes de T003 | Orquestador |
| G3 | **Lecturas del PO: validadas por PO (2026-12-02)**: escenario 7 como invariante sin orden de retirada (D3); escenario 6 en la caché del perfil con otro worktree nuevo (D10); repetir en un worktree existente no lanza (D10, BRD § 6.4). **Pendiente**: el PO reescribe BR-WTL-005 y los escenarios 6 y 7 de la ficha (§ Enmiendas que implica); Rene confirma el cambio de BR-WTL-005, que él aprobó con CTX-WTL-001. **Hecho (2026-12-02)**: el Arquitecto enmendó la fila de `raptor new … --agent claude` de ADR-GRD-007 (Enmienda 2026-12-02) y las demás filas de § Enmiendas que implica que no son del PO | Bloquea liberación | — | PO (BR y ficha), Rene (confirma) | PO |
| G4 | **Certificación con Claude Code real (macOS)**: (a) `claude --add-dir <dir> -- "<tarea>"` abre la sesión con esa tarea como prompt y esa carpeta como directorio adicional; (b) la skill de la carpeta adicional aparece en la sesión; (c) desde otra cuenta de usuario, `ps -axww` no muestra el argv de `claude`; (d) si Claude Code relee en caliente las skills de `--add-dir` (su documentación dice que sí): si se confirma, la caché pasa a una carpeta por lanzamiento, podada en el siguiente `launch.prepare`; (e) `claude --plugin-dir` como alternativa a `--add-dir` (sin dar acceso de archivos a la carpeta); (f) una tarea que empieza por `/`. Si (a) falla, la alternativa es `[<tarea>, "--add-dir", <dir>]`; si (c) falla, se documenta como riesgo de D5 | Bloquea liberación | — | T007, pasos manuales | Orquestador |
| G5 | **Linux y Windows**: en Windows el MVP no lanza (D4): falta validar la ACL del binario, `SetConsoleCtrlHandler` para el hijo en primer plano y el límite de 32 767 unidades UTF-16 de la línea de órdenes; `claude.cmd` y `claude.bat` se rechazan siempre (exigirían `cmd.exe`, prohibido por NFR-02). En Linux, `/proc/<pid>/cmdline` es legible para todos sin `hidepid` (D5) | Bloquea liberación en Linux y Windows | Solo Linux y Windows | Filas nuevas en `xplat-pendientes.md` (T008); etapa de validación multiplataforma | Arquitecto |

Lo que no bloquea nada va en [Notas del autor](#notas-del-autor), con su id `Gn`.

---

## 🔭 La forma

Al terminar, `raptor new` con `--agent` pide permiso al daemon antes de crear nada, crea el worktree como hoy, recibe del daemon la ruta y la carpeta de la skill, y se reemplaza por `claude`.

```mermaid
classDiagram
    class NewCmd:::modificado { <<modificado T006>> }
    class LaunchPlan:::nuevo { <<nuevo T005>> }
    class Conn:::modificado { <<modificado T004>> }
    class LaunchGrant:::nuevo { <<nuevo T004>> }
    class SkillCache:::nuevo { <<nuevo T003>> }
    class CreateWorktreeArm:::existente { <<existente>> }
    class AgentMatcher:::existente { <<existente>> }
    class skill_file:::existente { <<existente>> }
    NewCmd ..> Conn : launch.begin antes de crear nada
    Conn "1" --> "0..1" LaunchGrant : por conexión, un solo uso
    LaunchGrant ..> CreateWorktreeArm : anota el worktree creado en esta conexión
    Conn ..> SkillCache : launch.prepare
    SkillCache ..> skill_file : bytes exactos
    NewCmd ..> LaunchPlan : con la respuesta de launch.prepare
    LaunchPlan ..> AgentMatcher : el binario tiene que ser Claude Code
    classDef nuevo fill:#dcfce7,stroke:#16a34a,color:#14532d
    classDef modificado fill:#fef3c7,stroke:#d97706,color:#78350f
    classDef existente fill:#f1f5f9,stroke:#94a3b8,color:#334155
```

🟩 nuevo · 🟨 modificado · ⬜ existente (no cambia aquí; `CreateWorktreeArm` y `skill_file` llegan con G1 y G2).

El permiso pertenece a la conexión: si la CLI muere entre `begin` y `prepare`, no queda nada que reutilizar.

**Cómo fluye `raptor new feat-login --agent claude -- "añade el login"`:**

```mermaid
sequenceDiagram
    autonumber
    participant H as desarrollador
    participant C as raptor (CLI)
    participant D as daemon
    participant X as Executor
    participant K as claude
    H->>C: raptor new feat-login --agent claude -- tarea (T006)
    C->>C: valida la tarea, sin enviarla (T005)
    C->>D: launch.begin {repo_id, agent} (T002, T004)
    D->>D: Conn::reserved, auditoría, permiso en la conexión (T004)
    C->>D: seed.* y operation.prepare/run create-worktree, flujo de DS-US-WTL-001
    D->>X: create-worktree
    X-->>D: created {path, branch}
    D->>D: anota el worktree en el permiso (T004)
    C->>D: launch.prepare {} (T002, T004)
    D->>D: reserved con auditoría, consume el permiso, asegura la caché de la skill (T003, T004)
    D-->>C: worktree, rama, plan de la skill
    C->>C: cierra la conexión, resuelve claude, comprueba la terminal (T005)
    C->>K: exec claude --add-dir dir -- tarea, cwd en el worktree (T005)
```

El paso 4 decide: un rechazo ahí termina la orden sin semilla, sin rama y sin carpeta. El 13 no vuelve si `claude` arranca.

---

## 🚀 Plan de implementación

> Orden topológico (`Depende:`). Rutas relativas a la raíz del repo. Repos y perfiles temporales siempre, nunca este repo ni el perfil real (NFR-01).

### El trabajo de un vistazo

Tres frentes y un cierre: el contrato (T001, T002), el daemon (T003, T004), la CLI (T005, T006) y la verificación (T007, T008).

| # | Tarea | Depende | Aterriza en |
|---|---|---|---|
| T001 | Escribir en rojo las pruebas del contrato, del permiso y del lanzador | — | `crates/api/tests/`, `crates/core/tests/`, `apps/cli/src/` |
| T002 | Declarar el módulo `launch` del contrato | T001 | `crates/api/src/methods/` |
| T003 | Crear la caché de la skill en el perfil | T001, G2 | `crates/core/src/agent_skill.rs` |
| T004 | Servir `launch.begin` y `launch.prepare` en el daemon | T002, T003 | `crates/core/src/channel/` |
| T005 | Crear el lanzador de la CLI | T001 | `apps/cli/src/launch.rs` |
| T006 | Añadir `--agent` y la tarea a `raptor new` | T004, T005, G1 | `apps/cli/src/commands/new.rs`, `apps/cli/src/new.rs` |
| T007 | Prueba de extremo a extremo y certificación en macOS | T006 | `apps/cli/tests/us_wtl_013_new_agent.rs` |
| T008 | Cerrar la historia y las enmiendas | T007 | `docs/` |

### En qué orden

T002 y T005 arrancan ya; T003 espera a G2 y T006 a G1. Todo converge en T006.

```mermaid
graph LR
    T001 --> T002
    T001 --> T003
    T001 --> T005
    T002 --> T004
    T003 --> T004
    T004 --> T006
    T005 --> T006
    T006 --> T007
    T007 --> T008
```

### T001 — Escribir en rojo las pruebas del contrato, del permiso y del lanzador

**Objetivo.** Fijar en pruebas que compilan y fallan el contrato de `launch.*`, el rechazo a un agente y las reglas del lanzador. Las pruebas de la caché nacen en T003 y las de extremo a extremo en T007, porque dependen de G2 y G1.

**Ubicación.**
- `crates/api/tests/us_wtl_013_launch_wire.rs` (**CREATE**)
- `crates/core/tests/us_wtl_013_launch_authz.rs` (**CREATE**)
- `apps/cli/src/launch_tests.rs` (**CREATE**)
- `crates/api/src/methods/launch.rs` (**CREATE**, solo declaraciones: constantes, tipos y `GROUP`, sin `todo!()` en código de producción)
- `crates/api/src/methods/mod.rs` (**MODIFY**: `mod launch; pub use launch::*;` y `&launch::GROUP` en `GROUPS`)
- `apps/cli/src/launch.rs` (**CREATE**, firmas de § Firmas del stack que devuelven el rechazo o `None`, nunca `todo!()`)
- `apps/cli/src/main.rs` (**MODIFY**: `mod launch;`)

**Reglas**
- `us_wtl_013_launch_wire.rs`: los dos métodos existen con `reserved == true` y `mcp == false`; `LaunchPrepareResult` y `SkillPlanView` se serializan con la forma de § Contrato de API; ningún tipo de parámetros de `launch.*` tiene un campo para la tarea (el JSON de `LaunchBeginParams` y `LaunchPrepareParams` solo admite sus claves: `deny_unknown_fields`).
- `us_wtl_013_launch_authz.rs` (arnés de daemon de `crates/core/tests/channel.rs`): `launch.begin` desde una conexión `mcp` → `-32003` con `not-available-to-mcp`; desde un descendiente de un agente → `-32003` con `agent-ancestry`; las dos con su fila de auditoría `rejected`. `launch.prepare` sin permiso → `launch-no-grant`; con permiso y sin worktree creado en la conexión → `launch-no-worktree`; un segundo `prepare` → `launch-no-grant`.
- `launch_tests.rs`: las reglas de D8 y D9 (§ 9.4), sin procesos reales.
- Commit de los stubs antes de la línea base.

- **Depende:** —
- **Refs:** D7, D8, D9; ADR-GRD-007 § Validación 15
- **Aceptación:** `cargo test -p gitraptor-api --test us_wtl_013_launch_wire`, `cargo test -p gitraptor-core --test us_wtl_013_launch_authz` y `cargo test -p gitraptor-cli launch::` compilan y fallan

### T002 — Declarar el módulo `launch` del contrato

**Objetivo.** El grupo `launch` con sus dos métodos, sus tipos y sus dos códigos de error. Sin capacidad: son métodos nuevos (ADR-GRP-016).

**Ubicación.** `crates/api/src/methods/launch.rs` (**MODIFY**)

**Reglas**
- `method(LAUNCH_BEGIN, true, false)` y `method(LAUNCH_PREPARE, true, false)`, sin `.since(...)`.
- Bloque de errores: el siguiente libre al implementar (`FIRST_ERROR_BLOCK - k * ERROR_BLOCK_LEN`; hoy están ocupados k = 1, 2, 3, 4, 6, 7 y 8, y DS-US-WTL-001 declara un módulo `seed`). Códigos `launch-no-grant` y `launch-no-worktree`.
- Mensajes `error.launch-no-grant` y `error.launch-no-worktree` en `apps/cli/i18n/{en,es}/contract.txt` (lo exige `codes.rs`).
- Los tipos de § Tipos y datos compartidos, en este mismo archivo: `crates/api/src/lib.rs` está congelado.

- **Depende:** T001
- **Refs:** `extender-sin-archivos-compartidos.md` § Añadir un método, § Añadir un código de error
- **Aceptación:** `cargo test -p gitraptor-api --test us_wtl_013_launch_wire` y `cargo test -p gitraptor-api --test architecture` en verde

### T003 — Crear la caché de la skill en el perfil

**Objetivo.** El módulo del daemon que asegura la copia vigente de la skill en `<data>` y que dice si el worktree ya ve otra copia (D1, D2, D12). Espera a G2.

**Ubicación.**
- `crates/core/src/agent_skill.rs` (**CREATE**)
- `crates/core/src/agent_skill_tests.rs` (**CREATE**)
- `crates/core/src/lib.rs` (**MODIFY**: `pub mod agent_skill;`)

**Pasos**
1. `agent-skill/`: si no existe, `create_dir` con `0700`; si existe, `symlink_metadata` tiene que decir carpeta, no enlace, del uid del daemon. Si no, `Err`.
2. `ensure_current(data)`, comprobación de `Unchanged` sobre `cache_dir(data)` (`agent-skill/v<N>-<h12>`): `symlink_metadata` de cada componente hasta `.claude/skills/gitraptor/SKILL.md` (carpetas y un archivo regular, ninguno enlace, todos del uid del daemon); el árbol completo, recorrido con `read_dir` sin seguir enlaces, es exactamente `{.claude, .claude/skills, .claude/skills/gitraptor, .claude/skills/gitraptor/SKILL.md}`; los bytes son los de `skill_file()`; y `canonicalize(cache_dir) == cache_dir`. Si todo se cumple, `Unchanged` sin tocar nada.
   2.1 ⛔3.1 Comparar bytes, no la fecha ni la marca: una marca intacta con el cuerpo editado no vale.
   2.2 ⛔3.2 Un archivo de más en cualquier nivel (otra skill, un `CLAUDE.md`, un comando) invalida la carpeta: `--add-dir` lo cargaría.
3. Si no: construir en `agent-skill/.tmp-<16 hex del CSPRNG>` con `create_dir` por nivel (`0700`, nunca `create_dir_all`, fallando si existe), `SKILL.md` con `fsperm::create_private_file`, escribir y `sync_all`; después `0400` al archivo y `0500` a las carpetas, de dentro afuera. Si `cache_dir` existe, renombrarla antes a `agent-skill/.trash-<aleatorio>`. `rename(tmp, cache_dir)`. Devolver `Written`.
4. Podar: borrar toda entrada de `agent-skill/` distinta de `cache_dir` (otras versiones, `.tmp-*`, `.trash-*` y cualquier entrada ajena). Un enlace se borra como enlace, nunca su destino; una carpeta se recorre con `symlink_metadata`, dándole `0700` antes de vaciarla.
   4.1 ⛔3.3 Nunca seguir un enlace: ni al comprobar, ni al construir, ni al podar.
5. Cualquier error de los pasos 1 a 4 se devuelve como `Err`; T004 responde `Unavailable` (D2 (d)).
6. `visible_copy(worktree, main_checkout)`: `symlink_metadata` de `<worktree>/.claude/skills/gitraptor/SKILL.md`; si existe (archivo o enlace), `Some(Worktree)`. Si no existe `<worktree>/.claude/skills` y existe `<main>/.claude/skills/gitraptor/SKILL.md`, `Some(MainCheckout)`. Si no, `None`. Para la versión, leer como mucho 64 KiB, sin seguir enlaces, y buscar la línea de marca con `parse_mark` (la siguiente al `---` que cierra el frontmatter); `current` solo si los bytes son los de `skill_file()`.
   6.1 ⛔3.4 Nunca escribir, crear ni borrar nada bajo el worktree ni bajo el checkout principal.

> **Nota técnica.** Claude Code ≥ 2.1.277 solo carga la copia del worktree cuando este tiene `.claude/skills` propia, y si no, la del checkout principal (documentación consultada el 2026-12-02, `evidence`). Por eso basta con mirar esa carpeta y no hay que preguntar la versión de `claude`.

- **Depende:** T001, G2
- **Refs:** D1, D2, D12; DS-US-MCP-020 D4; security-review H-01
- **Aceptación:** `cargo test -p gitraptor-core agent_skill` en verde
- **Guard ⛔3.1:** `agent_skill::tests::an_edited_body_with_an_intact_mark_is_rewritten`
- **Guard ⛔3.2:** `agent_skill::tests::a_planted_sibling_skill_is_removed` y `agent_skill::tests::a_claude_md_in_the_cache_is_removed`
- **Guard ⛔3.3:** `agent_skill::tests::a_symlinked_component_is_not_added` (un enlace en cualquier componente: se reconstruye y el destino del enlace queda intacto)
- **Guard ⛔3.4:** `agent_skill::tests::visible_copy_writes_nothing` (árbol del worktree y del principal iguales antes y después, ignorados incluidos)

### T004 — Servir `launch.begin` y `launch.prepare` en el daemon

**Objetivo.** El permiso por conexión, la anotación del worktree creado y la respuesta con la skill (D7).

**Ubicación.**
- `crates/core/src/channel/conn/launch.rs` (**CREATE**: `impl Conn` con los dos brazos, como `conn/exception.rs`)
- `crates/core/src/channel/conn.rs` (**MODIFY**: campo `launch: Option<LaunchGrant>`, dos brazos en el `match` junto a los de su módulo, y la anotación tras `create-worktree`)

**Pasos**
1. `launch.begin`: `self.reserved(spec, Some(repo_id))`; si falla, devolver el error tal cual (ya auditado). El repo tiene que estar observado. Guardar `LaunchGrant { repo_id, agent, created: None }`; un segundo `begin` en la misma conexión lo reemplaza.
2. En el brazo de `operation.run`: si hay permiso para ese `repo_id` y la operación es `create-worktree` con resultado `created` (DS-US-MCP-019 D8), anotar `created = Some((path, branch))`. Otra operación no cambia el permiso.
3. `launch.prepare`: sin permiso → `launch-no-grant`; con permiso, `self.reserved(spec, Some(repo_id))` (auditado también al aceptar; security-review L-01); sin `created` → `launch-no-worktree`. Consumir el permiso (`take`).
4. Con `agent == ClaudeCode`: `visible_copy(worktree, principal)`; con `Some`, responder `InWorktree`; con `None`, `ensure_current(dirs.data)` y responder `AddDir`. Si `ensure_current` falla, responder `Unavailable { reason: "profile-write-failed" }` y que el lanzamiento siga. Con `agent == Codex`: `skill: None`.
   4.1 ⛔4.1 La tarea no existe en el daemon: ningún parámetro, campo ni línea de log de `launch.*` la lleva.
5. Log del daemon: una línea por petición con el método, el `repo_id`, la rama (saneada con `untrusted::sanitize`) y el resultado, como campos estructurados; nunca la ruta de la caché ni del worktree en texto libre. La rama no entra en la auditoría: `AuditRow` (`conn.rs`) no tiene columna para ella, y añadirla es un cambio de esquema fuera de esta historia.

- **Depende:** T002, T003
- **Refs:** D7, D12; ADR-GRP-005 § 6; ADR-GRD-007, Enmienda 2026-11-10
- **Aceptación:** `cargo test -p gitraptor-core --test us_wtl_013_launch_authz` en verde
- **Guard ⛔4.1:** `us_wtl_013_launch_authz::launch_params_reject_any_extra_field`

### T005 — Crear el lanzador de la CLI

**Objetivo.** Validar la tarea, resolver `claude`, construir el argv y reemplazar el proceso; y los textos de cuando no se lanza (D4, D6, D8, D9).

**Ubicación.**
- `apps/cli/src/launch.rs` (**MODIFY**)
- `apps/cli/src/mcp.rs` (**MODIFY**: `find_claude` y `shown_command` pasan a `pub(crate)`; sin otro cambio)
- `apps/cli/i18n/en/launch.txt` y `apps/cli/i18n/es/launch.txt` (**CREATE**, grupo `launch.`)

**Reglas**
- `validate_task` aplica D9 y devuelve un `TaskRefusal` cuyo texto nunca contiene la tarea.
- `resolve_claude` = `find_claude()`, después propietario del archivo canónico = uid del usuario o root, ninguna carpeta antecesora de la ruta canónica escribible por el grupo ni por otros, y `AgentMatcher::default().classify(&ruta) == ExeClass::ClaudeCode`; si algo falla, `None` (D8; security-review M-02).
- **Rutas del daemon** (`LaunchPrepareResult.worktree` y `SkillPlanView::AddDir.dir` son `Untrusted`; security-review M-01). `run` no lanza, e imprime `launch.manual`, si alguna viene truncada o con pérdida (`truncated || lossy`). El worktree tiene que ser una ruta absoluta, una carpeta que no sea enlace, con `canonicalize(p) == p`, y `<worktree>/.git` un archivo `gitdir:` que apunte a `<common>/worktrees/<id>` del repo del cwd. La carpeta de la skill tiene que ser igual a `agent_skill::cache_dir(ProfileDirs::data)`, calculada por la propia CLI.
- `launch_argv` devuelve el argv de D8 y nada más. `run` comprueba `stdin` y `stdout` con `IsTerminal` (sin terminal → no lanza, `launch.no-terminal`), cierra el cliente, prepara el entorno de D4 (quita `GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE`, `GIT_COMMON_DIR`, `GIT_OBJECT_DIRECTORY`, `GITRAPTOR_AGENT_EXECUTABLES` y `GITRAPTOR_PROFILE_DIR`; `PWD` = worktree; security-review L-03) y, en Unix, llama a `Command::new(claude).args(argv).current_dir(worktree).exec()`.
- **`cfg(windows)`**: `run` no lanza nada en el MVP; imprime `launch.manual` y sale con 0 (D4, G5; security-review M-03).
- Si `exec` vuelve con error: `launch.claude-failed` con el `io::ErrorKind`, después `launch.manual` y salida `ExitCode::FAILURE`.
- La orden a mano (`manual_command`) usa la ruta del worktree que dio el daemon, más `--add-dir '<carpeta>'` cuando el plan es `AddDir`. Nunca la tarea. Sanea cada ruta con `untrusted::sanitize` **antes** de entrecomillar; si el saneado cambia la ruta, no imprime una orden ejecutable sino la ruta saneada y el aviso de que contiene caracteres de control. En PowerShell duplica `'` y también U+2018 a U+201B (security-review L-02).
- `{branch}` y `{path}` de `launch.starting` y `launch.existing` pasan por `untrusted::sanitize`.
- ⛔5.1 Nunca `sh -c`, `cmd /c` ni una cadena concatenada para lanzar; nunca `claude.cmd` ni `claude.bat` (se rechaza la extensión en toda plataforma).
- ⛔5.2 La tarea nunca se pasa a `println!`, `eprintln!`, a un `Debug` derivado ni al log de la CLI: el tipo `Task` no implementa `Debug` ni `Display`.

> **Nota técnica.** `std` abre archivos y sockets con `O_CLOEXEC`, así que tras `exec` `claude` solo hereda 0, 1 y 2; cerrar el cliente antes es por claridad y lo comprueba T007.

- **Depende:** T001
- **Refs:** D4, D5, D6, D8, D9; ADR-MCP-001 § 8 (resolución de `claude`); security-review M-01, M-02, M-03, L-02, L-03
- **Aceptación:** `cargo test -p gitraptor-cli launch::` en verde
- **Guard ⛔5.3:** `launch::tests::a_lossy_or_foreign_path_is_not_launched` (ruta truncada, relativa, enlace, `.git` de otro repo y carpeta de skill distinta de `cache_dir`: en todos, sin lanzar y con `launch.manual`)
- **Guard ⛔5.4:** `launch::tests::the_child_environment_drops_git_and_gitraptor_variables`
- **Guard ⛔5.1:** `launch::tests::the_argv_is_fixed_and_never_a_shell`
- **Guard ⛔5.2:** `launch::tests::refusals_never_quote_the_task` (y, de extremo a extremo, `the_task_leaves_no_trace` en T007)

### T006 — Añadir `--agent` y la tarea a `raptor new`

**Objetivo.** La orden completa: permiso, creación de DS-US-WTL-001, preparación y lanzamiento, con sus salidas. Espera a G1.

**Ubicación.**
- `apps/cli/src/commands/new.rs` (**MODIFY**: `--agent <claude|codex>` como `clap::ValueEnum` con alias `claude-code`, `conflicts_with = "json"`, y `task: Vec<OsString>` tras `--`, `requires = "agent"`)
- `apps/cli/src/new.rs` (**MODIFY**: el flujo de los pasos)

**Pasos**
1. Con `--agent`: `validate_task` antes de conectar; si falla, el mensaje y salida de error.
2. `launch.begin {repo_id, agent}` justo después del `hello` y antes de `seed.status`. Con `reserved-refused`: `error.reserved-refused`, `launch.reserved.reason`, `launch.reserved.action` y el código de rechazo de `codes.rs`. No se llama a nada más.
3. El flujo de DS-US-WTL-001 T010 sin cambios, por la misma conexión. Si `create-worktree` responde `branch-checked-out`, imprimir `launch.existing` con `data.worktree` y salir con error (D10). Cualquier otro error, como hoy.
4. `--agent codex`: imprimir el resumen de DS-US-WTL-001 y `launch.codex`; salida 0.
5. `--agent claude`: `launch.prepare {}`; imprimir el resumen, la línea de la skill (`launch.skill.*`) y `launch.starting`; llamar a `launch::run`.
   5.1 ⛔6.1 Sin `--agent`, `raptor new` se comporta exactamente como en DS-US-WTL-001: el guard ⛔10.2 de esa spec (`raptor_new::raptor_new_starts_no_process_but_git`) sigue en verde.

- **Depende:** T004, T005, G1
- **Refs:** D7, D10, D11; DS-US-WTL-001 T010
- **Aceptación:** `cargo test -p gitraptor-cli new::` en verde y `cargo clippy --workspace --exclude gitraptor-desktop --all-targets -- -D warnings` en verde
- **Guard ⛔6.1:** `raptor_new::raptor_new_starts_no_process_but_git`

### T007 — Prueba de extremo a extremo y certificación en macOS

**Objetivo.** Los siete escenarios con el binario real, un `claude` de prueba y el daemon real; y la certificación manual de G4.

**Ubicación.** `apps/cli/tests/us_wtl_013_new_agent.rs` (**CREATE**)

**Reglas**
- Repo y perfil temporales con el arnés de `apps/cli/tests/ts_grp_010_agent_cli.rs` (agente simulado con `GITRAPTOR_AGENT_EXECUTABLES=raptor-fake-agent`) y el desarrollador en una pty con `/usr/bin/script -q /dev/null` (`apps/cli/tests/channel_process.rs`, `stop_as_developer`).
- **`claude` de prueba**: el propio binario del test copiado como `<tmp>/bin/claude` (`clone_binary`), con un test de entrada `claude_probe_entry` que solo actúa con `RAPTOR_CLAUDE_PROBE=<archivo>`: escribe en ese archivo su argv, su cwd, su pid y la lista de `/dev/fd`; espera al archivo de liberación `<archivo>.go` (con plazo) y sale con el código de `RAPTOR_CLAUDE_PROBE_EXIT` (0 por defecto). `PATH` = `<tmp>/bin:/usr/bin:/bin`. Igual para `codex`.
- Una prueba por fila de § 9.4; sin esperas fijas.
- Certificación manual (G4), en el Mac de Rene con Claude Code instalado y un repo de juguete: (a), (b) y (c) de G4, más el escenario 1 con `.worktreeinclude` real; resultado en el PR.

- **Depende:** T006
- **Refs:** Criterios de Certificación de US-WTL-001 y US-WTL-013; NFR-01
- **Aceptación:** `cargo test -p gitraptor-cli --test us_wtl_013_new_agent` en verde en macOS

### T008 — Cerrar la historia y las enmiendas

**Objetivo.** Dejar escrito lo que esta spec decide en sus documentos. No toca código.

**Ubicación.**
- `docs/requirements/features/worktree-lifecycle/user-stories/US-WTL-013-lanzar-agente-e-instalar-skill.md` (**MODIFY**: `status: implemented` si los siete escenarios pasan en macOS)
- `docs/architecture/xplat-pendientes.md` (**MODIFY**: filas de G5)
- `docs/requirements/release-plan.md` (**MODIFY**)

**Reglas**
- Las enmiendas de § Enmiendas que implica las redacta el Arquitecto en su propio PR, cuando G3 se cierre; esta tarea no las aplica.
- No se edita `docs/ARTIFACTS.md`.

- **Depende:** T007
- **Refs:** § Enmiendas que implica, `AGENTS.md`
- **Aceptación:** revisión de Arquitecto y PO; `/aadd-analyze` sin BLOCKER

---

> Las secciones siguientes son de referencia. Se abren desde la tarea que las cita.

## Estructura de ficheros

```text
# Contrato (T001, T002)
crates/api/src/methods/launch.rs                ← CREATE  grupo launch, tipos, errores
crates/api/src/methods/mod.rs                   ← MODIFY  mod launch; GROUPS
crates/api/tests/us_wtl_013_launch_wire.rs      ← CREATE
apps/cli/i18n/{en,es}/contract.txt              ← MODIFY  error.launch-no-grant, error.launch-no-worktree
# Daemon (T003, T004)
crates/core/src/lib.rs                          ← MODIFY  pub mod agent_skill
crates/core/src/agent_skill.rs                  ← CREATE  caché y copia visible
crates/core/src/agent_skill_tests.rs            ← CREATE
crates/core/src/channel/conn/launch.rs          ← CREATE  brazos de launch.*
crates/core/src/channel/conn.rs                 ← MODIFY  campo launch, dispatch, anotación de created
crates/core/tests/us_wtl_013_launch_authz.rs    ← CREATE
# CLI (T001, T005, T006)
apps/cli/src/main.rs                            ← MODIFY  mod launch
apps/cli/src/launch.rs                          ← CREATE  validación, resolución, argv, exec
apps/cli/src/launch_tests.rs                    ← CREATE
apps/cli/src/mcp.rs                             ← MODIFY  find_claude, shown_command pub(crate)
apps/cli/i18n/{en,es}/launch.txt                ← CREATE
apps/cli/src/commands/new.rs                    ← MODIFY  --agent, tarea
apps/cli/src/new.rs                             ← MODIFY  flujo
# Extremo a extremo y documentos (T007, T008)
apps/cli/tests/us_wtl_013_new_agent.rs          ← CREATE
docs/…                                          ← MODIFY  (T008)
```

Sin cambios: `apps/mcp/` entero (D11), `apps/desktop/`, `crates/core/src/executor/` (la creación es de DS-US-WTL-001), `crates/api/src/mcp_view/agent_guide.rs` (solo se lee).

**Puntos calientes compartidos**: `methods/mod.rs::GROUPS`, el `match` de `conn.rs`, `crates/core/src/lib.rs`, `apps/cli/src/main.rs` y `contract.txt`. Cada cambio es una línea aditiva; el segundo en entrar rebasa. `commands/new.rs` y `new.rs` los crea DS-US-WTL-001: esta spec añade una opción y una rama del flujo.

---

## Contratos compartidos

### Tipos y datos compartidos

```rust
// crates/api/src/methods/launch.rs (CREATE)
pub const LAUNCH_BEGIN: &str = "launch.begin";       // reservado, fuera del MCP
pub const LAUNCH_PREPARE: &str = "launch.prepare";   // reservado, fuera del MCP
pub const LAUNCH_NO_GRANT: ErrorSpec;                // "launch-no-grant"
pub const LAUNCH_NO_WORKTREE: ErrorSpec;             // "launch-no-worktree"

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum LaunchAgent { ClaudeCode, Codex }

#[derive(Serialize, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct LaunchBeginParams { pub repo_id: String, pub agent: LaunchAgent }

#[derive(Serialize, Deserialize, Debug, Default)]
#[serde(deny_unknown_fields)]
pub struct LaunchPrepareParams {}

#[derive(Serialize, Deserialize, Debug)]
pub struct LaunchPrepareResult {
    pub worktree: Untrusted,          // ruta canónica del worktree creado en esta conexión
    pub branch: Untrusted,
    pub skill: Option<SkillPlanView>, // None con Codex
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum SkillPlanView {
    AddDir { dir: Untrusted, version: u32, written: bool },          // written=false: ya estaba (escenario 6)
    InWorktree { place: SkillPlace, version: Option<u32>, current: bool },
    Unavailable { reason: String },                                   // "profile-write-failed"
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum SkillPlace { Worktree, MainCheckout }

// crates/core/src/channel/conn/launch.rs (CREATE)
pub(crate) struct LaunchGrant {
    pub repo_id: String,
    pub agent: LaunchAgent,
    pub created: Option<(PathBuf, String)>,   // (ruta, rama) de create-worktree en esta conexión
}

// crates/core/src/agent_skill.rs (CREATE)
#[derive(Debug, PartialEq, Eq)]
pub enum CacheOutcome { Written, Unchanged }

#[derive(Debug, PartialEq, Eq)]
pub struct VisibleCopy { pub place: SkillPlace, pub version: Option<u32>, pub current: bool }

// apps/cli/src/launch.rs (CREATE)
pub(crate) struct Task(String);             // sin Debug ni Display (⛔5.2)
pub(crate) enum TaskRefusal { Many, NotUtf8, TooLong, LeadingDash }
pub(crate) enum ShellKind { Posix, PowerShell }
```

**Argv de `claude`** (D8), la única forma que construye `launch_argv`:

| Skill | Tarea | argv tras la ruta de `claude` |
|---|---|---|
| `AddDir` | sí | `--add-dir`, `<dir>`, `--`, `<tarea>` |
| `AddDir` | no | `--add-dir`, `<dir>` |
| otra o ninguna | sí | `--`, `<tarea>` |
| otra o ninguna | no | (vacío) |

**Textos** (`apps/cli/i18n/{es,en}/launch.txt`, grupo `launch.`; `{command}` la construye `manual_command`):

| Clave | es | en |
|---|---|---|
| `launch.reserved.reason` | lanzar un agente es una operación reservada al desarrollador | starting an agent is reserved to the developer |
| `launch.reserved.action` | el desarrollador ejecuta `raptor new <rama> --agent claude` desde su terminal; para crear el worktree sin lanzar: `raptor new <rama>` | the developer runs `raptor new <branch> --agent claude` from their terminal; to create the worktree without starting an agent: `raptor new <branch>` |
| `launch.skill.added` | skill de GitRaptor v{version}: cargada en esta sesión, sin escribir en el worktree | GitRaptor skill v{version}: loaded for this session, nothing written to the worktree |
| `launch.skill.in-repo` | skill de GitRaptor v{version}: la del repo | GitRaptor skill v{version}: the repo's copy |
| `launch.skill.outdated` | la skill del repo es la v{version} y la actual es la v{current}: actualízala con `raptor agent guide > .claude/skills/gitraptor/SKILL.md` | the repo's skill is v{version} and the current one is v{current}: update it with `raptor agent guide > .claude/skills/gitraptor/SKILL.md` |
| `launch.skill.unavailable` | skill de GitRaptor no disponible ({reason}); Claude Code arranca sin ella | GitRaptor skill unavailable ({reason}); Claude Code starts without it |
| `launch.starting` | Lanzando Claude Code ({claude}) en {branch}… | Starting Claude Code ({claude}) in {branch}… |
| `launch.claude-missing` | Claude Code no se lanzó: no hay un `claude` de Claude Code en tu PATH. El worktree queda listo. | Claude Code was not started: there is no Claude Code `claude` on your PATH. The worktree is ready. |
| `launch.claude-failed` | Claude Code no se lanzó ({error}). El worktree queda listo. | Claude Code was not started ({error}). The worktree is ready. |
| `launch.no-terminal` | Claude Code no se lanzó: la entrada o la salida no es una terminal. El worktree queda listo. | Claude Code was not started: input or output is not a terminal. The worktree is ready. |
| `launch.manual` | Para lanzarlo a mano:\n  {command}\ny escríbele tu tarea. | To start it yourself:\n  {command}\nthen give it your task. |
| `launch.codex` | GitRaptor todavía no lanza Codex (solo Claude Code). El worktree {branch} queda listo. Para abrir Codex en él:\n  {command}\ny escríbele tu tarea. | GitRaptor does not start Codex yet (only Claude Code). The worktree {branch} is ready. To open Codex in it:\n  {command}\nthen give it your task. |
| `launch.existing` | {branch} ya tiene su worktree en {path}. GitRaptor solo lanza un agente al crear el worktree. Para abrirlo a mano:\n  {command} | {branch} already has its worktree at {path}. GitRaptor only starts an agent when it creates the worktree. To open one yourself:\n  {command} |
| `launch.task.many` | pon la tarea entre comillas: después de `--` va un solo argumento | quote the task: only one argument goes after `--` |
| `launch.task.not-utf8` | la tarea no es texto UTF-8 válido | the task is not valid UTF-8 text |
| `launch.task.too-long` | la tarea pasa de {max} KiB | the task is longer than {max} KiB |
| `launch.task.leading-dash` | la tarea no puede empezar por `-`: Claude Code la leería como una opción. Empieza con una palabra, p. ej. `-- "Tarea: --verbose en los logs"` | the task cannot start with `-`: Claude Code would read it as an option. Start it with a word, e.g. `-- "Task: --verbose in the logs"` |

`{command}`: POSIX `cd '<ruta>' && <bin>[ --add-dir '<dir>']`; PowerShell `Set-Location -LiteralPath '<ruta>'; <bin>[ --add-dir '<dir>']`. Cada ruta se sanea con `untrusted::sanitize` antes de entrecomillar; si el saneado la cambia, no se imprime orden ejecutable. Comillas simples escapadas: `'\''` en POSIX; en PowerShell se duplican `'` y U+2018 a U+201B. `{claude}`, `{branch}` y `{path}` también van saneados.

### Ciclos de vida (DI)

| Servicio / componente | Ámbito / ciclo de vida | Razón |
|---------------------|------------------|--------|
| `LaunchGrant` | Uno por conexión; nace en `launch.begin`, se consume en `launch.prepare`, muere con la conexión | D7: un solo uso, sin token |
| Caché de la skill | Persistente en `<data>`, una carpeta por `GUIDE_VERSION` | D1, D2 |
| `Task` | Pila de la CLI, hasta el `exec` | D5 |

### Firmas del stack

```rust
// crates/core/src/agent_skill.rs (CREATE)
pub fn cache_dir(data: &Path) -> PathBuf;                                   // <data>/agent-skill/v<N>-<h12>; pura, la usa también la CLI (M-01)
pub fn ensure_current(data: &Path) -> std::io::Result<(PathBuf, CacheOutcome)>;
pub fn visible_copy(worktree: &Path, main_checkout: &Path) -> Option<VisibleCopy>;

// crates/core/src/channel/conn/launch.rs (CREATE)
impl Conn {
    fn launch_begin(&mut self, params: LaunchBeginParams) -> Result<(), ErrorObject>;
    fn launch_prepare(&mut self, params: LaunchPrepareParams) -> Result<LaunchPrepareResult, ErrorObject>;
    fn launch_note_created(&mut self, repo_id: &str, path: &Path, branch: &str); // desde operation.run
}

// apps/cli/src/launch.rs (CREATE)
pub(crate) fn validate_task(args: &[OsString]) -> Result<Option<Task>, TaskRefusal>;
pub(crate) fn resolve_claude() -> Option<PathBuf>;
pub(crate) fn launch_argv(skill: Option<&SkillPlanView>, task: Option<&Task>) -> Vec<OsString>;
pub(crate) fn manual_command(bin: &str, worktree: &Path, skill: Option<&SkillPlanView>, shell: ShellKind) -> String;
pub(crate) fn run(client: Client, prepared: &LaunchPrepareResult, task: Option<Task>) -> ExitCode; // en Unix no vuelve si claude arranca

// crates/core/src/channel/authz.rs (existente, sin cambios)
pub struct AgentMatcher { /* … */ }
impl AgentMatcher { pub fn classify(&self, exe: &Path) -> ExeClass; }   // Default: clasificador de producción

// apps/cli/src/mcp.rs (MODIFY: visibilidad)
pub(crate) fn find_claude() -> Option<PathBuf>;
pub(crate) fn shown_command(args: &[OsString]) -> String;
```

---

## Contrato de API

Canal JSON-RPC del daemon (`api-contract-ipc.md`), módulo nuevo `launch`. Sin capacidad nueva: un cliente descubre los métodos en `hello.methods`.

| Método | Reservado | MCP | Parámetros | Resultado | Errores |
|---|:---:|:---:|---|---|---|
| `launch.begin` | sí | no | `{ "repo_id": "<id>", "agent": "claude-code" \| "codex" }` | `{}` | `reserved-refused` (`-32003`, `data.reason`), repo no observado (código existente) |
| `launch.prepare` | sí | no | `{}` | `LaunchPrepareResult` | `reserved-refused`, `launch-no-grant`, `launch-no-worktree` |

Ejemplo de `launch.prepare` sin copia en el repo:

```json
{ "worktree": "/Users/r/orca/workspaces/shop/feat-login", "branch": "feat-login",
  "skill": { "kind": "add-dir", "dir": "/Users/r/Library/Application Support/gitraptor/agent-skill/v1-3f9a0c2b71de", "version": 1, "written": false } }
```

CLI: `raptor new <rama> [--no-seed] [--agent <claude|codex>] [-- <tarea>]`. `--agent` choca con `--json`; `-- <tarea>` exige `--agent`.

### Forma del error y del cuerpo de respuesta

Errores JSON-RPC del canal, con la forma de siempre:

```json
{ "jsonrpc": "2.0", "id": 7, "error": { "code": -32003, "message": "reserved to the developer", "data": { "reason": "agent-ancestry" } } }
```

`launch-no-grant` y `launch-no-worktree` llevan `data: null`. En la CLI, cada código se presenta con su mensaje de `contract.txt`; con `reserved-refused`, además `launch.reserved.reason` y `launch.reserved.action`. La auditoría de `launch.begin` usa la fila de siempre (`AuditRow`: operación, repo, resultado, motivo, cliente, cadena), sin ningún campo de la tarea.

### Forma de la configuración

_No aplica — esta entrega no lee configuración: la ruta de la caché sale de `ProfileDirs::data` y `claude` del `PATH`._

### Valores numéricos

| Concepto | Valor | Fuente |
|---------|-------|--------|
| Tamaño máximo de la tarea | 16 KiB (16 384 bytes UTF-8) | D9. ⚠️ **ASSUMPTION**: margen amplio sobre `ARG_MAX` (1 MiB en macOS) |
| Lectura máxima de un `SKILL.md` del repo | 64 KiB | T003 paso 4 |
| Permisos de la caché | `agent-skill/` y la carpeta temporal `0700`; al publicar, archivo `0400` y carpetas `0500` | D2, T003 |
| Nombre de la carpeta de contenido | `v<GUIDE_VERSION>-<12 hex del SHA-256 de skill_file()>` | D2 |
| Sufijo aleatorio de `.tmp-` y `.trash-` | 16 hex (64 bits) del CSPRNG del SO | T003 |
| Plazo del `claude` de prueba esperando su liberación | 30 s | T007 |
| Versión mínima de Claude Code para la lectura a través | 2.1.277 | Documentación de Claude Code (`evidence`) |

---

## Modelo de datos

La única persistencia es la caché de la skill en el perfil; sin base de datos ni migraciones.

```text
<data>/agent-skill/                     0700, del uid del daemon
└── v<N>-<h12>/                        0500, el único hijo tras podar
    └── .claude/skills/gitraptor/      0500
        └── SKILL.md                   0400, bytes de skill_file() (con la marca D4); nada más en el árbol
```

Al cambiar el texto de la skill cambia `<h12>`: el siguiente `launch.prepare` construye la carpeta nueva en `.tmp-<aleatorio>`, la renombra y poda todo lo demás. Ningún dato del repo, de la tarea ni del worktree entra en la caché.

---

## Estrategia de pruebas y cobertura

### 9.1 Pirámide de pruebas

| Tipo | Cantidad | Tareas dueñas | Herramientas | Cuándo |
|------|---------:|-------------|---------|------|
| Unit | 18 | T003, T005, T006 | `cargo test` | PR gate |
| Integration | | T001, T002, T004 | `cargo test` con el arnés de daemon | PR gate |
| E2E | 14 | T007 | `cargo test` con el binario real, pty y `claude` de prueba (macOS) | PR gate en macOS |
| Security | incluidas arriba | T001, T004, T005, T007 | — | PR gate |

### 9.2 Umbrales de cobertura

El repo no fija umbrales numéricos. Camino crítico al 100 %: el rechazo de `launch.begin` (MCP, agente, sin terminal), la construcción del argv, la validación de la tarea y el invariante de privacidad.

### 9.3 Datos de prueba

- Repos temporales con `gitraptor-testkit` y perfil temporal (`ProfileDirs::under_root`), nunca este repo ni el perfil real.
- `claude` y `codex` de prueba: el binario del test copiado con ese nombre (T007), sin shell.
- Tarea canario única por prueba (`canary-<uuid>`) para buscarla después en todo lo escrito.
- Agente simulado: `raptor-fake-agent` con `GITRAPTOR_AGENT_EXECUTABLES` (builds de depuración).

### 9.4 Comportamientos críticos verificados

**Escenarios de la historia** (e2e, `apps/cli/tests/us_wtl_013_new_agent.rs`):

- [ ] Esc. 1 · una orden crea, deja la skill y lanza: `one_command_creates_copies_and_launches`. Worktree `feat-login` con `target/x` copiado; el `claude` de prueba recibe exactamente `["--add-dir", <cache>, "--", "añade el login"]` y su cwd es el worktree; `<cache>/.claude/skills/gitraptor/SKILL.md` == `skill_file()`; mientras espera, `sessions.list` muestra una sesión de Claude Code en `feat-login`.
- [ ] Esc. 2 · un agente no lanza: `an_agent_cannot_launch_an_agent`, tres filas: la CLI como hijo del agente, JSON-RPC directo del agente (`launch.begin`) y una conexión con perfil `mcp`. En las tres: `-32003`, fila de auditoría `rejected`, ni rama ni carpeta ni semilla, el `claude` de prueba no corrió. Después, `raptor new feat-x --no-seed` del agente crea el worktree (US-MCP-019).
- [ ] Esc. 3 · Codex: `codex_creates_the_worktree_and_prints_the_command`. Worktree creado; ningún proceso de prueba corrió; la salida contiene `cd '<ruta>' && codex` y no contiene la tarea.
- [ ] Esc. 4 · `claude` no arranca: `a_missing_claude_leaves_the_worktree_and_the_command` (sin `claude` en `PATH`), `a_claude_that_is_not_claude_code_is_not_started` (un `claude` escribible por el grupo, y un binario `claude-wrapper` enlazado como `claude` que el clasificador no reconoce) y `an_exec_failure_is_reported` (`claude` sin permiso de ejecución). En los tres: worktree creado, `launch.manual`, salida ≠ 0.
- [ ] Esc. 5 · un solo lanzamiento: `the_agent_is_started_once`. El `claude` de prueba sale con 3 → `raptor` sale con 3; el contador de arranques vale 1 tras un plazo; ningún proceso del binario `raptor` de la prueba sigue vivo después del arranque; ningún método del canal acepta un prompt (`us_wtl_013_launch_wire::no_launch_method_carries_a_task`).
- [ ] Esc. 6 · skill vigente no se reescribe: `agent_skill::tests::the_current_copy_is_not_rewritten` (inode y mtime iguales) y e2e `a_second_launch_does_not_rewrite_the_skill` (otro worktree nuevo; `written: false`).
- [ ] Esc. 7 · el worktree queda como estaba: `launching_leaves_the_worktree_as_created`. Lista de archivos con su hash (ignorados incluidos, sin `.git`) del worktree lanzado == la de un worktree hermano creado con `raptor new` sin `--agent`; ninguna ruta `.claude/skills` en él.

**Reglas de esta spec**:

- [ ] Privacidad (D5): `the_task_leaves_no_trace`. La tarea canario no aparece en ningún archivo del perfil temporal (auditoría, log, oplog, caché), ni en stdout ni stderr de `raptor`; solo en el archivo del `claude` de prueba.
- [ ] Repetir en un worktree existente (D10): `relaunch_on_an_existing_worktree_starts_nothing`.
- [ ] Copia del repo (D12): `agent_skill::tests::a_repo_copy_is_the_visible_one` (versionada en el worktree; y lectura a través desde el principal) y e2e `a_tracked_skill_means_no_add_dir` (argv sin `--add-dir`, aviso de versión vieja).
- [ ] Sin descriptores heredados (D4): el `claude` de prueba solo ve 0, 1 y 2 en `/dev/fd`.
- [ ] Sin terminal no se lanza: `no_terminal_no_launch` (stdin desde `/dev/null`, sin pty).
- [ ] Argv y tarea (D8, D9), unit: `the_argv_is_fixed_and_never_a_shell` (las cuatro filas de la tabla), `a_task_starting_with_a_dash_is_refused` (el mensaje dice cómo reformularla), `a_task_over_16_kib_is_refused`, `more_than_one_task_argument_is_refused`, `refusals_never_quote_the_task`.
- [ ] Rutas, entorno y Windows (M-01, L-03, M-03), unit: `a_lossy_or_foreign_path_is_not_launched`, `the_child_environment_drops_git_and_gitraptor_variables`, `on_windows_nothing_is_launched` (`cfg(windows)`).
- [ ] Caché (D2, H-01), unit: `an_edited_body_with_an_intact_mark_is_rewritten`, `a_planted_sibling_skill_is_removed`, `a_claude_md_in_the_cache_is_removed`, `a_symlinked_component_is_not_added`, `everything_else_in_agent_skill_is_pruned` (sin seguir enlaces: el destino de un enlace plantado sigue intacto), `visible_copy_writes_nothing`.
- [ ] Binario (D8, M-02), e2e: `a_claude_in_a_group_writable_folder_is_not_started` (carpeta antecesora escribible por el grupo) y la ruta resuelta aparece en `launch.starting`.
- [ ] CLI: `agent_conflicts_with_json` y `an_unknown_agent_is_refused_before_anything` (`clap`).

### 9.5 Plataformas

| Plataforma | Cómo se verifica | Pendiente |
|---|---|---|
| macOS | Unit, integración y e2e en local; certificación manual (G4) | — |
| Linux | Unit e integración en CI `ubuntu-latest`; el camino `exec` es el mismo de Unix | e2e con pty (`script -qc`) y la exposición de `/proc/<pid>/cmdline` (G5) |
| Windows | Compila y `on_windows_nothing_is_launched`: en el MVP no lanza, imprime la orden | ACL del binario, `SetConsoleCtrlHandler`, línea de 32 767 UTF-16; rechazo de `.cmd`/`.bat` (G5, fila de `xplat-pendientes.md`) |

---

## Gate de seguridad

| Control | Cómo se cumple | Prueba |
|---|---|---|
| Reservado al desarrollador (ADR-GRD-007, Enmienda 2026-11-10; ADR-GRP-005 § 6) | `launch.begin` y `launch.prepare` reservados y auditados los dos, también al aceptar (L-01); rechazo antes de crear nada | `an_agent_cannot_launch_an_agent`, `us_wtl_013_launch_authz` |
| Fuera del MCP (NFR-02, BR-WTL-004) | `mcp: false`; `Conn::reserved` responde `not-available-to-mcp` a una conexión del MCP | `us_wtl_013_launch_wire`, fila MCP del esc. 2 |
| Sin shell, argv fijo (NFR-02) | `Command::new(<ruta canónica>)` con el argv de la tabla; sin `sh`, `cmd` ni cadenas | `the_argv_is_fixed_and_never_a_shell` |
| Allowlist del binario | `find_claude` (carpetas absolutas, archivo regular, sin escritura para otros) + propietario uid o root + ninguna carpeta antecesora escribible por otros. `AgentMatcher` solo **reconoce** el binario (acepta cualquier archivo llamado `claude`) para que S1 lo muestre; no garantiza su integridad. Nunca `.cmd`/`.bat`. Ruta resuelta visible en `launch.starting` | `a_claude_that_is_not_claude_code_is_not_started`, `a_claude_in_a_group_writable_folder_is_not_started` |
| Rutas que devuelve el daemon (M-01) | Sin truncar ni con pérdida, absolutas, canónicas, no enlace, `.git` `gitdir:` del repo; la carpeta de la skill es `cache_dir` calculada por la CLI | `a_lossy_or_foreign_path_is_not_launched` |
| Entorno del hijo (L-03) | Sin `GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE`, `GIT_COMMON_DIR`, `GIT_OBJECT_DIRECTORY`, `GITRAPTOR_AGENT_EXECUTABLES` ni `GITRAPTOR_PROFILE_DIR`; `PWD` = worktree | `the_child_environment_drops_git_and_gitraptor_variables` |
| Caché de la skill (H-01) | Árbol exacto, sin enlaces, uid propio, bytes iguales, canónica; si no, reconstrucción atómica y poda | `a_planted_sibling_skill_is_removed`, `a_claude_md_in_the_cache_is_removed`, `a_symlinked_component_is_not_added` |
| Windows (M-03) | En el MVP no lanza; imprime la orden | `on_windows_nothing_is_launched` |
| Validación de entradas | Rama: la de DS-US-WTL-001 (nombre de ref y plantilla). Tarea: D9. Ruta de lanzamiento: solo la que da el daemon. Parámetros del canal con `deny_unknown_fields` | `refusals_never_quote_the_task`, `launch_params_reject_any_extra_field` |
| Privacidad de la tarea (ADR-GRP-012, D5) | Ni daemon, ni log, ni auditoría, ni salida; `Task` sin `Debug` | `the_task_leaves_no_trace` |
| Un solo lanzamiento (BRD § 6.4) | `exec`; ningún método reenvía prompts | `the_agent_is_started_once` |
| Escritura en el sistema de archivos | Solo en `<data>/agent-skill`, sin seguir enlaces, temporal y renombrado; nada en el worktree ni en el principal (NFR-01) | `visible_copy_writes_nothing`, `launching_leaves_the_worktree_as_created` |
| Riesgo residual aceptado | Un agente puede tocar la caché con su shell hasta el siguiente lanzamiento (D2) o lanzar `claude` por su cuenta: GitRaptor no es la vía, como I-01 de ADR-MCP-001 § 9. Del mismo usuario, también: `PATH` o `.zshrc` alterados, el salto `#!/usr/bin/env node` y un script llamado `claude` en una carpeta escribible por el usuario (D8) | — |
| Alcance de la reserva (I-01) | La reserva es **política más auditoría, no contención**: los rodeos que ADR-GRP-005 § 6 y ADR-GRD-007 § 2 ya aceptan (desacople del árbol con `setsid` o `launchctl submit`, `tmux send-keys`, `osascript`, código plantado que el humano ejecuta) pasan los controles 1 a 3; quedan auditados, pero `launch.*` no tiene ventana D5 porque no relaja ninguna política | — |

**Revisión de seguridad (2026-12-02)**: CAMBIOS REQUERIDOS (0 críticos, 1 alto, 3 medios, 4 bajos), aplicados y **validados por security-review (2026-12-02)**:

| Hallazgo | Dónde se aplica |
|---|---|
| H-01 · la caché solo protegía `SKILL.md` | D2, T003 (pasos 1 a 5, guards ⛔3.2 y ⛔3.3), § Modelo de datos, G4 (d) y (e) |
| M-01 · rutas `Untrusted` del daemon | T005 (rutas del daemon, guard ⛔5.3) |
| M-02 · `AgentMatcher` reconoce, no garantiza | D8, T005 (`resolve_claude`), `launch.starting` |
| M-03 · Windows | D4, G5, T005 (`cfg(windows)`), § 9.5 |
| L-01 · `launch.prepare` auditado | D7, T004 paso 3 |
| L-02 · entrecomillado y saneado | T005, § Textos (`{command}`) |
| L-03 · entorno del hijo | D4, T005 (guard ⛔5.4) |
| L-04 · NUL, `-` y `/` iniciales | D9, G4 (f) |
| I-01 · la reserva no es contención | Fila «Alcance de la reserva» de esta tabla |

Corre `/security-review --scope devspec docs/requirements/features/worktree-lifecycle/dev-specs/US-WTL-013-lanzar-agente-e-instalar-skill.md` antes de mezclar. Para `security-expert`, el foco: D5 (argv en la tabla de procesos) y D2 (`--add-dir` da acceso de archivos al agente).

---

## Fuera de alcance

| Ítem / no-objetivo | Historia que lo cubre | Gate (cómo se verifica) |
|----------------|--------------------|-------------------------|
| Botón «Nuevo agente» de la app de escritorio | Historia de desktop por escribir (PO) | `apps/desktop/` sin cambios en el diff |
| Skill durable en el repo y bloque en `AGENTS.md`/`CLAUDE.md` | US-MCP-021, US-MCP-022 | `agent_skill.rs` no escribe fuera de `<data>` (`visible_copy_writes_nothing`) |
| Relanzar, supervisar o enviar más prompts | Ninguna (BRD § 6.4) | Ningún método `launch.*` acepta texto (`no_launch_method_carries_a_task`) |
| Lanzar Codex o Cursor | D2 de producto: después del MVP | `LaunchAgent` solo tiene `ClaudeCode` y `Codex`, y `Codex` no lanza (esc. 3) |
| Abrir otra terminal o una pestaña de Orca | App de escritorio | Sin `osascript` ni dependencias nuevas en `apps/cli/Cargo.toml` |
| Herramienta MCP para lanzar | Ninguna (D11) | `apps/mcp/` sin cambios |

---

## Enmiendas que implica

Las filas del Arquitecto están **aplicadas** (Decisión del orquestador (2026-12-02), validada por Arquitecto; el coordinador autorizó aplicarlas en el mismo PR que esta spec). Las del PO (BR-WTL-005 y la ficha) las aplica el PO en paralelo. `xplat-pendientes.md` queda para T008.

| Documento | Cambio | Estado |
|---|---|---|
| ADR-GRD-007, Enmienda 2026-11-10, fila `raptor new … --agent claude` | «La skill que instala se escribe con el mismo instalador y marca de US-MCP-021 y es reversible» → «La skill la materializa el daemon en el perfil, con la marca de DS-US-MCP-020, y Claude Code la carga con `--add-dir`: no se escribe en el worktree». Añadir que la reserva cubre todo `--agent` (D7) | Aplicada: fila cambiada y nueva Enmienda 2026-12-02 |
| BR-WTL-005 (CTX-WTL-001) | Texto propuesto por el PO (validada por PO, 2026-12-02): «Al lanzar Claude Code en un worktree nuevo, la skill de GitRaptor para agentes queda disponible para el agente lanzado, sin escribir nada en el worktree ni en el repo.» Se conserva la promesa de disponibilidad (solo para la sesión lanzada) y la segunda frase se sustituye por la garantía de no escribir, porque no hay nada que quitar | PO, en paralelo; Rene confirma |
| US-WTL-013, escenarios 1, 6 y 7 | Redacción del PO (validada por PO, 2026-12-02). Esc. 1: «la skill de GitRaptor para agentes está disponible para Claude Code en ese worktree». Esc. 6: «Dado la skill de la versión actual ya guardada por un lanzamiento anterior, cuando el desarrollador lanza otro agente en otro worktree nuevo, entonces no se reescribe la skill; y repetir el lanzamiento en un worktree ya existente no lanza nada». Esc. 7: «Dado un worktree lanzado con la skill, entonces es idéntico al creado sin `--agent`: no hay nada que quitar». Un lanzamiento en un worktree existente es otra capacidad y pediría enmendar BRD § 6.4 | PO, en paralelo |
| US-MCP-021, Requisitos Técnicos | Quitar «Instalador único: `raptor new` reutiliza este módulo»: `raptor new` no escribe en el repo (D1) | Aplicada |
| DS-US-WTL-001, guard ⛔10.2 | Precisar «sin `--agent`» (esta spec mantiene la prueba) | Aplicada, también en su checklist, en Fuera de alcance y en dos menciones a «instalar la skill» |
| ADR-MCP-001, Enmienda 2026-11-10, punto F («Un instalador, varios llamantes») | `raptor new` ya no reutiliza el instalador: tachado y nota con D1 | Aplicada (hallada en el barrido del 2026-12-02) |
| US-MCP-020 (ficha, «Bloquea») y CTX-MCP-001 (relación con US-WTL-013 y P-MCP-39) | «instala la guía en el worktree» → la deja en el perfil y la carga con `--add-dir` | Aplicada como nota fechada, sin reescribir lo decidido entonces (hallada en el barrido del 2026-12-02) |
| `xplat-pendientes.md` | Filas de G5 (T008) | T008 |

---

## Notas del autor

| ID | Nota | Acción | Owner |
|----|------|--------|-------|
| G6 | La tarea queda en el historial de la shell del desarrollador, porque la escribió en la línea de órdenes. GitRaptor no lo controla | Ninguna | — |
| G7 | Con Claude Code < 2.1.277 no hay lectura a través: si la única copia está en el principal sin versionar, el agente lanzado no la ve (D12 no pasa `--add-dir`). La versión instalada el 2026-11-21 era 2.1.330 (DS-US-MCP-020 D1) | Ninguna | — |
| G8 | La fila `accepted` de `launch.begin` dice que el desarrollador pidió lanzar, no que `claude` arrancara: tras `exec` no queda nadie que lo anote. La flota lo muestra por S1 | Ninguna | — |
| G9 | El permiso no caduca por tiempo porque la primera compilación de la semilla puede tardar minutos entre `begin` y `prepare`; lo acotan la conexión y el único uso | Ninguna | — |
| G10 | `--add-dir` puede repetirse en la orden a mano que imprime GitRaptor; si el desarrollador abre otra sesión sin ella, esa sesión no tiene la skill hasta US-MCP-021 | Ninguna | PO |
