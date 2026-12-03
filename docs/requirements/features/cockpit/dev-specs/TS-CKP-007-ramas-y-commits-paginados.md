---
id: DS-TS-CKP-007
title: "Dev Spec — Lista de ramas del repo y página de commits de una rama o un rango, filtrable"
type: dev-spec
status: implemented
created: 2026-12-02
updated: 2026-12-03
story: TS-CKP-007
feature: cockpit
domain: GRP
scope: backend
frontend_surface: false
stack: rust
profile: backend-service
tooling: [cargo]
related:
  context: ../context.md
  story: ../technical-stories/TS-CKP-007-ramas-y-commits-paginados.md
  adrs: [ADR-GRP-001, ADR-GRP-005, ADR-GRP-009, ADR-GRP-011, ADR-GRP-013, ADR-GRP-016, ADR-GRP-017, ADR-MCP-001, ADR-CKP-003]
  api_spec: null
  design_spec: null
  contracts: [DS-US-CKP-022, DS-TS-CKP-006, DS-US-CKP-012]
must_read:
  - ../technical-stories/TS-CKP-007-ramas-y-commits-paginados.md
  - ./US-CKP-022-grafo-carriles.md
  - ./TS-CKP-006-diff-de-commit.md
  - ./US-CKP-012-ver-diff.md
  - ../../desktop/user-stories/US-DSK-017-busqueda.md
  - ../../desktop/user-stories/US-DSK-012-ramas-crear-cambiar-borrar.md
  - ../../guardrails/user-stories/US-GRD-018-autoria-commits-persona-y-agente.md
  - ../../../../architecture/extender-sin-archivos-compartidos.md
  - ../../../../architecture/decisions/ADR-GRP-009-frontera-solo-lectura-git.md
  - ../../../../architecture/decisions/ADR-GRP-011-presupuesto-frescura.md
  - ../../../../architecture/decisions/ADR-GRP-016-extension-registro-capacidades.md
  - ../../../../architecture/decisions/ADR-GRP-017-app-escritorio-cliente-daemon.md
  - ../../../../../crates/git/src/reader.rs
  - ../../../../../crates/git/src/lane.rs
  - ../../../../../crates/git/src/diff/commit.rs
  - ../../../../../crates/git/src/refname.rs
  - ../../../../../crates/api/src/graph.rs
  - ../../../../../crates/api/src/methods/graph.rs
  - ../../../../../crates/api/src/methods/mod.rs
  - ../../../../../crates/api/src/untrusted.rs
  - ../../../../../crates/api/tests/legacy_protocols.rs
  - ../../../../../crates/core/src/channel/query.rs
  - ../../../../../crates/core/src/channel/graph.rs
  - ../../../../../crates/core/src/channel/diff/commit.rs
  - ../../../../../crates/core/src/channel/mcp_status.rs
  - ../../../../../crates/core/src/channel/conn.rs
  - ../../../../../crates/core/tests/ts_ckp_006_boundary.rs
  - ../../../../../crates/core/tests/ts_ckp_006_diff_query.rs
  - ../../../../../crates/testkit/src/canary.rs
  - ../../../../../crates/testkit/src/repogen.rs
evidence: []
lineage:
  supersedes: []
  superseded_by: []
  migration_adr: null
  migration_guide: null
constitution_gates: []
validation:
  must_read_resolved: true
  gaps_blocking: 0
  ready_to_implement: true
  blocked_tasks: []
  gaps_release: 0
  ready_to_release: true
tags: [cockpit, desktop, ramas, historial, busqueda, paginacion, consultas-bajo-demanda, solo-lectura, dep-dsk-3, nfr-05, sec-12, ui-2]
---

# DS-TS-CKP-007 · Lista de ramas y página de commits servidas por el motor

## Contexto rápido

Al terminar, la app de escritorio puede pedir al daemon todas las ramas del repo (no solo las de los agentes) y recorrer por páginas los commits de cualquiera de ellas o de un rango `base..rama`, buscando por texto del asunto o por autor, en un repo de 100K commits. Hoy no puede: el canal solo publica los 50 primeros commits de cada worktree sobre la base (`graph.lanes`), sin cursor, sin autor y sin ramas sueltas, y la app no lee Git por su cuenta (Q-DSK-1, ADR-GRP-017 § 1).

Para eso, la entrega monta dos consultas bajo demanda, cada una en sus módulos propios de las tres capas (contrato, lector Git, canal):

- `refs.list`: ramas locales y de seguimiento remoto con su punta, su rama de seguimiento y el ahead/behind frente a ella, el worktree que la tiene sacada y el agente de ese worktree;
- `log.page`: una página de commits del más reciente al más antiguo por fecha de commit, con cursor opaco guardado en la conexión, filtros literales por asunto y autor, y topes de commits examinados y de tiempo;
- una comprobación estática que impide lanzar procesos, resolver revspecs o leer el correo del autor en los módulos nuevos.

El alcance es el de la [TS-CKP-007](../technical-stories/TS-CKP-007-ramas-y-commits-paginados.md) y su revisión del PO (2026-12-02); aquí no se reabre. Las decisiones de diseño están en § Decisiones.

| Término | Qué es aquí |
|---|---|
| Rev | Punto de partida de `log.page`: una ref completa (`refs/heads/…` o `refs/remotes/…`) o un oid completo |
| Base | Rev opcional cuyo historial se excluye: la página trae `base..rev` |
| Punta fijada | Oid al que resolvieron `rev` y `base` en la primera página; el cursor recorre siempre desde ella |
| Posición | Commits del recorrido ya consumidos (entregados o examinados y descartados) al cerrar una página |
| Examinado | Commit del recorrido que la página leyó y comparó con los filtros, se entregara o no |
| Cursor | Asa opaca de 32 caracteres hex que apunta a una entrada de la tabla de cursores de la conexión |
| Alcanzable | Commit al que se llega desde `refs/heads/`, `refs/remotes/`, `refs/tags/` o `HEAD` del repo (D5 de DS-TS-CKP-006) |
| Modo rápido | Regla de los workers: tests de los crates afectados en local; el CI corre la suite completa |

> **Modo rápido (fast mode).** Cada tarea verifica con los tests afectados que nombra su `Aceptación`; no se corre `cargo test --workspace` en local. El CI corre la suite completa antes de mezclar. Los tests de rendimiento solo corren en `cargo bench` (perfil release), nunca en los tests de depuración.

### Decisiones

Todas son **Decisión del orquestador (2026-12-02), validada por Arquitecto**. Las tareas las incorporan como reglas.

| # | Decisión | Alternativa descartada y por qué |
|---|---|---|
| D1 | **Dos módulos nuevos del contrato, uno por método**: `refs` (`refs.list`) y `log` (`log.page`), cada uno con su `methods/<módulo>.rs` y su archivo de tipos (`crates/api/src/refs.rs`, `crates/api/src/history.rs`). Se declaran `method(REFS_LIST, false, false).since(CAPABILITIES_PROTOCOL)` y `method(LOG_PAGE, false, false).since(CAPABILITIES_PROTOCOL)`, como `graph.lanes` y los `diff.*` (D14 de DS-US-CKP-022). El cliente los descubre por su nombre en `hello.methods`; no hay capacidad (`CAP_*`) porque ninguna forma existente cambia. **No se sube versión**: el protocolo sigue en 9 (ADR-GRP-016 § 1) y el contrato de la CLI (`cli_contract.rs`) no cambia porque ningún subcomando consume estos métodos | Meterlos en el módulo `graph`: el prefijo del método debe ser el del módulo (test de `methods`), y `graph.lanes` tiene otro dueño. Una capacidad `log.page`: solo hace falta para cambiar la forma de algo que existe (guía de extensión § Añadir una capacidad) |
| D2 | **Perfil: ninguno se ofrece ni se atiende al perfil `mcp`**. `offered` (`conn.rs:884-889`) filtra por `m.mcp`, y `dispatch` responde `not-found` a lo no ofrecido. Una ventana de la app con perfil `mcp` por su ascendencia recibe `not-found` sin control nuevo (D9 de DS-TS-CKP-006). El residuo G1 de DS-US-CKP-012 (TUI lanzada por un agente con perfil completo) se acepta como allí: el agente ya lee esos commits con `git log` | Negar por solicitante en cada petición: duplica la decisión de perfil de DS-TS-GRP-009 |
| D3 | **Cursor opaco guardado en la conexión**, con el patrón de `McpCursors` (`crates/core/src/channel/mcp_status.rs:486-522`): el cursor es un asa de **32 caracteres hex en minúscula** (16 bytes de `getrandom`) que apunta a una entrada en memoria de la tabla `LogCursors` de esa conexión. La entrada guarda `repo_id`, los parámetros de la primera página (`rev`, `base`, `text`, `author`), la punta fijada de `rev` y la de `base`, la posición, el oid del último commit consumido, `examined_total` y el instante de emisión. La tabla guarda como mucho **8** cursores (se descarta el más viejo) y cada uno vale **10 minutos** desde que se emitió. Un cursor no se consume: repetir una página con el mismo cursor da la misma página mientras la punta no se mueva. La tabla muere con la conexión y nunca se persiste. Así, el cursor de otra conexión, uno manipulado, uno caducado o uno descartado son la misma entrada ausente (sin oráculo) | Cursor sin estado (posición y oids firmados con un MAC por conexión): necesita una clave y un formato de varios cientos de bytes, y aun así exige comparar la conexión. Guardar el recorrido vivo de gix entre páginas: retiene el conjunto de commits vistos (megas por cursor) y ata un recorrido a un hilo |
| D4 | **Validación del cursor.** Si no cumple `^[0-9a-f]{32}$` es `invalid-params`. Si es bien formado y la tabla no lo tiene o caducó, el resultado es `restart {reason: expired}`. Con cursor, `repo_id`, `rev`, `base`, `text` y `author` deben ser idénticos a los guardados; otro valor es `invalid-params` (error del cliente). `limit` puede cambiar entre páginas | Aceptar solo el cursor sin repetir los parámetros: la app ya los tiene, y compararlos detecta un cursor reutilizado para otra búsqueda |
| D5 | **Estabilidad ante commits nuevos: la punta se fija y, si se mueve, vuelve a empezar.** La primera página resuelve `rev` y `base` a oids y el recorrido de toda la cadena de cursores sale de esos oids, así un commit nuevo no desplaza páginas ni duplica commits. En cada página siguiente, si `rev` o `base` son refs, se vuelven a resolver: si alguna apunta a otro oid o ya no existe, el resultado es `restart {reason: tip-moved}` y la app pide la primera página. Un oid como `rev` o `base` no se mueve nunca; su alcanzabilidad se comprueba solo en la primera página (D7) | Continuar desde la punta fijada aunque la ref se mueva: entregaría commits que tras un `--amend` o un rebase ya no están en la rama, y la ficha pide «vuelve a empezar». Comprobar todas las refs del repo: con una flota de agentes haciendo commits, cualquier página volvería a empezar |
| D6 | **Reanudar = recorrer desde la punta fijada y saltar `posición` commits**, comprobando que el commit en `posición − 1` es el último consumido; si no lo es, `restart {reason: tip-moved}`. El salto no lee asunto ni autor (solo el orden del recorrido) y cuenta contra el plazo de la página. Su coste crece con la profundidad: en el repo de 100K commits el banco mide la página a 90.000 commits de la punta (§ Valores numéricos). Si el salto no cabe en el plazo, la página sale vacía con `cut: time`, `has_more: true` y un cursor nuevo con la misma posición | Guardar la frontera del recorrido en el cursor: con orden por fecha la frontera puede tener miles de oids y el conjunto de vistos no cabe en una entrada de 8 por conexión |
| D7 | **Rev y base.** `LogRev` es `{"ref": "<nombre completo>"}` o `{"oid": "<hex>"}`. Una ref debe empezar por `refs/heads/` o `refs/remotes/`, pasar `RefName::new` (`crates/git/src/refname.rs:15`) y medir como mucho 1.024 bytes; otra cosa es `invalid-params`. Una ref que no existe o no apunta a un commit es `not-found`. Un oid debe pasar `is_full_oid` (`crates/git/src/diff/commit.rs`); su alcanzabilidad se decide con la misma regla y el mismo recorrido que `diff.commit` (D5 de DS-TS-CKP-006): no existe, no alcanzable, no es commit o corte del recorrido son el mismo `not-found` con el mismo mensaje. Nunca `rev_parse` ni revspec | Aceptar nombres cortos (`main`): ambiguos entre rama local, remota y etiqueta, y abren la puerta a revspecs. `refs.list` ya da el nombre completo |
| D8 | **Recorrido y orden.** Sin base, `self.repo.rev_walk([tip])`; con base, `RepoReader::only_in_walk(tip, hidden)` (`reader.rs:620-629`), así el rango coincide con el ↑ del stream y con `graph.lanes` con la misma política de `commit-graph`. Los dos con `Sorting::ByCommitTime(NewestFirst)`, como `RepoReader::lane` (`lane.rs:78-84`). `only_in_walk` y `lane` no cambian | Orden topológico: exige recorrer la historia entera antes de la primera página (decisión del PO de 2026-12-02 en la ficha) |
| D9 | **Datos por commit**: `oid`, `parents` (como mucho 16 oids) y `parents_total`, `summary` (primera línea, `\r` final fuera, cortada a 256 bytes en frontera de carácter, `Untrusted`), `author` (nombre del autor, cortado a 256 bytes, `UntrustedName`) y `committed_utc_ms`. **Nunca el correo** del autor ni del committer, ni el cuerpo del mensaje, ni el nombre del committer. El tipo del lector Git no tiene campo de correo y el código no llama a `commit_identity` (`reader.rs:507`), que sí lo lee. **Sin campo de actor**: la app escribe «sin atribuir» en cada commit hasta `graph.commit-actor` (D7 de DS-US-CKP-022), que añadirá un campo opcional sin tocar el resto | Dar el correo en una ventana local: la flota se mira en pantalla compartida (D6 de DS-US-CKP-022) y la decisión del PO de 2026-12-02 lo descarta |
| D10 | **Filtros literales sobre lo que se ve.** `text` filtra por subcadena del `summary` entregado (los 256 bytes) y `author` por subcadena del `author` entregado; los dos sin distinguir mayúsculas (`to_lowercase` de Unicode en ambos lados) y como literal (`str::contains`, nunca regex ni glob). Con los dos, se exigen los dos. Cada filtro mide de 1 a 256 bytes y no admite caracteres de control (C0, DEL, C1); otra cosa es `invalid-params`. No hay filtro por agente: un campo `agent` es un campo de más (`deny_unknown_fields`) y responde `invalid-params` hasta `graph.commit-actor`. **No hay filtro por ruta** (US-DSK-017) | Buscar en la línea entera o en el cuerpo: encontraría commits por texto que el usuario no ve en el resultado |
| D11 | **`Co-Authored-By` no sirve de agente, ni en el filtro ni por commit** (resuelve la pregunta abierta del PO en la ficha). El trailer es texto del mensaje que escribe quien hace el commit: cualquiera puede poner «Co-Authored-By: Claude» (SEC-12), y US-GRD-018 lo trata como coautoría declarada que la política comprueba en el momento del commit, no como atribución. La atribución del motor vive en los eventos (ADR-GRP-013, D7 de DS-US-CKP-022) y entra por `graph.commit-actor`. Además obligaría a leer el cuerpo de cada commit examinado. El filtro `author` mira solo el nombre del autor | Usar el trailer como agente del filtro: mostraría como «agente» un texto del repo sin verificar y daría dos fuentes de atribución que pueden discrepar con la del motor |
| D12 | **Topes de `log.page`**: página por defecto **50**, máxima **200** (`limit` de 1 a 200; otro valor es `invalid-params`). Como mucho **10.000** commits examinados por petición (`cut: examined`), plazo de **2.000 ms** por petición, salto incluido (`cut: time`), posición máxima `MAX_ANCESTRY_WALK` (2.000.000, `cut: walk-limit`, `has_more: false`). Respuesta serializada ≤ **768 KiB** (`cut: bytes`: se quitan commits del final y la posición queda tras el último entregado). El plazo y la cancelación se miran cada 64 commits, como `lane` | Un tope de tiempo sin tope de examinados: el número de commits revisados dependería de la máquina y la app no podría decir «en qué se buscó» de forma estable |
| D13 | **Forma del resultado de `log.page`**: `LogPage { computed_at_utc_ms, outcome }`, con `outcome` etiquetado por `state`: `page { commits, examined, examined_total, has_more, cut, next_cursor }`, `restart { reason: expired | tip-moved }` o `repo-unavailable {}`. `examined` son los commits leídos en esta petición tras el salto; `examined_total`, la posición al cerrar la página (lo que la app enseña como «se buscó en N commits»). `next_cursor` solo va con `has_more: true`. Sin resultados, la página sale con `commits: []`, `examined_total` y `has_more` | Errores nuevos para «vuelve a empezar» o «repo no listo»: la ficha pide no crear códigos si el resultado puede expresar el caso |
| D14 | **`refs.list`**: ramas locales (`local_branches`) y de seguimiento remoto (`remote_branches`, sin `*/HEAD`) con nombre completo (`refs/heads/` + nombre corto o `refs/remotes/` + nombre corto), `kind` (`local` / `remote`), `tip` y, solo en locales, `tracking` (de `branch_upstream`) con `ahead`/`behind` de `ahead_behind` hasta `MAX_DIVERGENCE_WALK`, o `upstream-missing`, o `not-counted` cuando el plazo de la petición ya pasó. Orden: locales y luego remotas, cada grupo por nombre en orden de bytes. Filtro opcional `name_contains`: subcadena literal sin distinguir mayúsculas del nombre corto, 1 a 256 bytes, sin controles. Tope **500** ramas por respuesta y ≤ 768 KiB; `total` cuenta todas las que pasan el filtro, `has_more` dice si quedan y `cut` dice por qué (`count` o `bytes`). Sin cursor: la app afina con el filtro | Paginar ramas con cursor: 500 ramas cubren la prueba de NFR-05 y la búsqueda de ramas es un filtro (US-DSK-017, escenario 2) |
| D15 | **Worktree y agente de una rama** salen del estado que publica `engine.snapshot` (`ctx.bus.snapshot()`): un worktree `Ready` con `HeadView::Branch {name}` igual al nombre corto de una rama local da su `worktree` (la raíz, `Untrusted`). El agente es el `actor` de la sesión presente más antigua de ese worktree, leída con `ctx.control.sessions_list` (`include_ended: false`) antes de encolar, la misma regla que el color de la fila de la flota (D8 de DS-US-CKP-022). Sin sesión, `agent` falta. Si la lectura de sesiones falla, ninguna rama lleva agente y la consulta sigue | Leer las sesiones en el hilo de consultas: `sessions_list` pasa por el bucle del motor y no tiene token de cancelación |
| D16 | **Repo desconocido o no listo**, con la regla de D19 de DS-US-CKP-022: `repo_id` mal formado → `invalid-params` (`super::diff::valid_repo_id`); desconocido con el motor en `Observing` → `not-found`; desconocido antes de `Observing`, o repo no `Observed` o sin worktrees → resultado `repo-unavailable {}`. Errores reutilizados: `invalid-params`, `not-found`, `query-busy`, `query-cancelled` e `INTERNAL` («log failed», «refs failed»). **Ningún código nuevo** | El `diff-unavailable` de `diff.worktree`: es un código del bloque del módulo `diff` y su `data` habla de diffs |
| D17 | **Pool y cancelación**: las dos consultas usan `QueryTable::register`, `QueryPool::submit` y `QueryTable::run` (`crates/core/src/channel/query.rs`) sin cambios, con su consulta en vuelo por conexión, la cola global de 4, `query.cancel`, `query-busy` y `query-cancelled` (D1 de DS-TS-CKP-006). El plazo de pruebas es `ChannelConfig.test_diff_deadline` en `debug_assertions`, el de toda consulta bajo demanda (D18 de DS-US-CKP-022) | Un pool propio: daría a la app un segundo presupuesto de consultas |
| D18 | **Lectura sin filtros ni procesos** (ADR-GRP-009 § 1, NFR-01): `RepoReader::open(common_dir, &ReaderOptions::default())`, como `diff.commit`; solo gitoxide, ningún proceso hijo, nada se escribe en el repo ni en el perfil. Cada consulta deja una línea de log `refs_list` (`repo`, `ms`, `refs`, `cut`) o `log_page` (`repo`, `ms`, `commits`, `examined`, `cut`, `resumed`); ni nombres de rama, ni oids, ni filtros, ni asuntos, ni autores (SEC-05, SEC-12) | Registrar el texto buscado: es texto del usuario y no ayuda al diagnóstico |
| D19 | **Tarjeta de fitness CKP007-FIT**: un test estático, como CKP006-FIT, que lee el código de producción de `crates/git/src/{history,branches}.rs` y `crates/core/src/channel/{history,refs}.rs` (y `history/`) y falla si aparece `Command`, `std::process`, `rev_parse`, `revision::Spec`, `merge_bases`, `commit_identity`, `email`, `Regex` o `regex` | Confiar en GRP007-WRITERS: impide un `git` hijo, no un revspec ni la lectura del correo |
| D20 | **Alcanzabilidad compartida con `diff.commit`**: el cuerpo de `RepoReader::reachable` (`crates/git/src/diff/commit.rs`) pasa a `pub(crate) fn reached_from_shown_refs(&self, wanted, deadline, stop)`, y `reachable` delega en ella con `limits.deadline`. Sin cambio de comportamiento: los tests de TS-CKP-006 son el guard. Así `log.page` y `diff.commit` aceptan los mismos commits (N3 de DS-TS-CKP-006) | Copiar el recorrido en `history.rs`: dos reglas de «alcanzable» que divergen al primer ajuste, y la app ofrecería commits que el diff rechaza |

---

## 📋 Índice

> **Para aprobar:** [Contexto rápido](#contexto-rápido) · [⚠️ Gaps](#gaps-y-violaciones-de-la-constitución) · [🔭 La forma](#la-forma) · [El trabajo de un vistazo](#el-trabajo-de-un-vistazo).
> **Para implementar:** [🚀 Plan](#plan-de-implementación), en orden. Las `_(ref)_` se abren desde la tarea que las cita.

| Sección | Propósito |
|---------|-----------|
| [Contexto rápido](#contexto-rápido) | Qué se construye, el glosario y las decisiones |
| [⚠️ Gaps y violaciones de la constitución](#gaps-y-violaciones-de-la-constitución) | Qué impide empezar |
| [🔭 La forma](#la-forma) | Piezas, cambios y flujo |
| [🚀 Plan de implementación](#plan-de-implementación) | T001…T007, en orden |
| ↳ [El trabajo de un vistazo](#el-trabajo-de-un-vistazo) | Tareas en tabla y su orden |
| [Estructura de ficheros](#estructura-de-ficheros) _(ref)_ | Árbol anotado de ficheros |
| [Contratos compartidos](#contratos-compartidos) _(ref)_ | Tipos y firmas |
| [Contrato de API](#contrato-de-api) _(ref)_ | Métodos, códigos y topes |
| [Modelo de datos](#modelo-de-datos) _(ref)_ | No aplica |
| [Estrategia de pruebas y cobertura](#estrategia-de-pruebas-y-cobertura) _(ref)_ | Criterio → test |
| [Gate de seguridad](#gate-de-seguridad) | Checklist pre-merge |
| [Fuera de alcance](#fuera-de-alcance) | Lo que esta entrega no toca |
| [Notas del autor](#notas-del-autor) _(ref)_ | Lo que no bloquea |

---

## ⚠️ Gaps y violaciones de la constitución

_No gaps. Ready to implement._ Las dependencias de la ficha (US-CKP-012, US-CKP-022) y TS-CKP-006 están en `main`; T001 empieza comprobando los símbolos que usa.

El repo no tiene `architecture-constitution.md` en la cascada. Restricciones activas, de [AGENTS.md](../../../../../AGENTS.md) y los ADRs: `unsafe_code = forbid` (ADR-GRP-001), protocolo congelado en 9 y métodos en el archivo de su módulo (ADR-GRP-016), lectura solo con `gix` sin filtros ni procesos (ADR-GRP-009 § 1), nada de esto al MCP (BR-14, NFR-02), texto del repo como no confiable (SEC-12). Ninguna tarea las viola. La guía de extensión dice «métodos sin `.since`»; se sigue el precedente de `graph.lanes` y `diff.*` (D14 de DS-US-CKP-022), que ya está anotado como desfase de la guía.

---

## 🔭 La forma

Al terminar, el contrato tiene dos módulos nuevos (`refs`, `log`), el lector Git dos módulos de lectura (`branches`, `history`) y el canal dos consultas que se sirven por el pool de US-CKP-012, con una tabla de cursores por conexión.

```mermaid
classDiagram
    class LogPage:::nuevo { <<nuevo T001>> }
    class LogOutcome:::nuevo { <<nuevo T001>> }
    class RefsList:::nuevo { <<nuevo T001>> }
    class GitLogPage:::nuevo { <<nuevo T003>> }
    class GitBranchList:::nuevo { <<nuevo T002>> }
    class reached_from_shown_refs:::modificado { <<modificado T003>> }
    class only_in_walk:::existente { <<existente>> }
    class LogCursors:::nuevo { <<nuevo T005>> }
    class LogCursorEntry:::nuevo { <<nuevo T005>> }
    class Connection:::modificado { <<modificado T001>> }
    class QueryTable:::existente { <<existente>> }
    LogPage "1" --> "1" LogOutcome : page, restart o repo-unavailable
    GitLogPage ..> only_in_walk : el rango base..rev usa el recorrido del ↑ del stream
    GitLogPage ..> reached_from_shown_refs : un oid se acepta con la regla de diff.commit
    Connection "1" --> "1" LogCursors : una tabla por conexión, muere con ella
    LogCursors "1" --> "0..8" LogCursorEntry : se descarta la más vieja
    Connection "1" --> "1" QueryTable : una consulta en vuelo
    RefsList ..> GitBranchList : mapeo en el canal
    classDef nuevo fill:#dcfce7,stroke:#16a34a,color:#14532d
    classDef modificado fill:#fef3c7,stroke:#d97706,color:#78350f
    classDef existente fill:#f1f5f9,stroke:#94a3b8,color:#334155
```

🟩 nuevo · 🟨 modificado · ⬜ existente. Cada pieza dice qué tarea la toca.

Lo que el diagrama dice y la prosa no: la tabla de cursores es de la conexión, no del daemon, así que un cursor no sale de ella aunque se copie a otra.

**Cómo fluye:**

```mermaid
sequenceDiagram
    autonumber
    participant App as app · historial
    participant Api as canal (log.page)
    participant C as núcleo · channel/history
    participant T as LogCursors
    participant P as QueryPool
    participant G as lector · RepoReader
    App->>Api: log.page {repo_id, rev, base?, text?, author?, limit?, cursor?} (T001)
    Api->>C: brazo de dispatch: valida parámetros y repo (T005)
    C->>T: con cursor, busca la entrada y compara parámetros (T005)
    C->>P: registra el token y encola (T005)
    P->>G: log_page desde la punta fijada, salta la posición, examina con filtros (T003)
    G-->>P: commits, examinados, posición, corte
    P->>T: emite el cursor siguiente si quedan commits (T005)
    P-->>App: LogPage: page, restart o repo-unavailable (T005)
```

El paso que no se adivina es el 5: la página siguiente no sigue un recorrido guardado, lo rehace desde la punta fijada y salta la posición; si una ref se movió, ni siquiera recorre y responde `restart {tip-moved}`. `refs.list` sigue el mismo camino sin los pasos 3 y 7.

---

## 🚀 Plan de implementación

> Orden topológico (`Depende:`). Rutas relativas a la raíz del repo.

### El trabajo de un vistazo

Dos frentes y un cierre: contrato y tests en rojo (T001); ramas (T002, T004) e historial (T003, T005) en paralelo; frontera y rendimiento (T006) y cierre (T007).

| # | Tarea | Depende | Aterriza en |
|---|---|---|---|
| T001 | Declarar el contrato y escribir en rojo los tests con los stubs | — | `crates/api/src/`, `crates/git/src/`, `crates/core/src/channel/`, `crates/*/tests/ts_ckp_007_*.rs` |
| T002 | Listar las ramas con su seguimiento y su ahead/behind | T001 | `crates/git/src/branches.rs` |
| T003 | Recorrer una página de historial con salto, filtros y topes | T001 | `crates/git/src/history.rs`, `crates/git/src/diff/commit.rs` |
| T004 | Servir `refs.list` desde el pool | T002 | `crates/core/src/channel/refs.rs` |
| T005 | Guardar los cursores por conexión y servir `log.page` desde el pool | T003 | `crates/core/src/channel/history.rs`, `crates/core/src/channel/history/cursor.rs` |
| T006 | Fijar la frontera con CKP007-FIT, el canario, los secretos y el banco | T004, T005 | `crates/core/tests/`, `crates/core/benches/` |
| T007 | Cerrar la ficha y apuntar las historias de la app al contrato | T006 | `docs` |

### En qué orden

Dos frentes paralelos tras T001 (ramas e historial) que se juntan en la verificación.

```mermaid
graph LR
    T001 --> T002
    T001 --> T003
    T002 --> T004
    T003 --> T005
    T004 --> T006
    T005 --> T006
    T006 --> T007
```

### T001 — Declarar el contrato y escribir en rojo los tests con los stubs

> **Estado (2026-12-02):** los tipos de `api`, `methods/{refs,log}.rs`, `legacy_protocols.rs`, los stubs de `git` y del canal y `conn.rs` ya existen (commit de stubs, antes de la línea base): no se recrean ni se pisan. Queda en T001 solo escribir los archivos de test del contrato (`ts_ckp_007_*`, `cursor_tests.rs`).

**Objetivo.** Los criterios CKP007-001 a CKP007-013 en rojo contra tipos y firmas que ya compilan. Fuera: cualquier cálculo real.

**Ubicación.**
- `crates/api/src/refs.rs` (**CREATE**): tipos de `refs.list` (§ Tipos y datos compartidos)
- `crates/api/src/history.rs` (**CREATE**): tipos y constantes de `log.page`
- `crates/api/src/lib.rs` (**MODIFY**): `pub mod history;` y `pub mod refs;`
- `crates/api/src/methods/refs.rs` (**CREATE**): `REFS_LIST` y su `GROUP`
- `crates/api/src/methods/log.rs` (**CREATE**): `LOG_PAGE` y su `GROUP`
- `crates/api/src/methods/mod.rs` (**MODIFY**): `mod log; mod refs;`, `pub use log::*; pub use refs::*;` y `&log::GROUP, &refs::GROUP` en `GROUPS`
- `crates/api/tests/legacy_protocols.rs` (**MODIFY**): `"refs.list"` y `"log.page"` en `AFTER_FREEZE_FULL`, no en `AFTER_FREEZE_MCP`
- `crates/git/src/branches.rs` (**CREATE**): firmas con cuerpo stub
- `crates/git/src/history.rs` (**CREATE**): firmas con cuerpo stub
- `crates/git/src/lib.rs` (**MODIFY**): `pub mod branches;` y `pub mod history;`
- `crates/core/src/channel/refs.rs` (**CREATE**): `start` stub
- `crates/core/src/channel/history.rs` (**CREATE**): `start` stub y `pub(super) mod cursor;`
- `crates/core/src/channel/history/cursor.rs` (**CREATE**): `LogCursors` con cuerpos stub
- `crates/core/src/channel/mod.rs` (**MODIFY**): `mod history;` y `mod refs;`
- `crates/core/src/channel/conn.rs` (**MODIFY**): el campo `log_cursors`, su inicialización y dos brazos tras `GRAPH_LANES`
- `crates/api/tests/ts_ckp_007_wire.rs` (**CREATE**)
- `crates/git/tests/ts_ckp_007_branches.rs` (**CREATE**)
- `crates/git/tests/ts_ckp_007_history.rs` (**CREATE**)
- `crates/core/tests/ts_ckp_007_query.rs` (**CREATE**)

**Pasos**
1. Comprobar en `main` que existen: `RepoReader::{only_in_walk, local_branches, remote_branches, branch_upstream, ahead_behind, resolve_ref}`, `RefName::new`, `Count`, `MAX_ANCESTRY_WALK`, `gitraptor_git::diff::is_full_oid`, el `fn reachable` de `crates/git/src/diff/commit.rs`, `QueryTable::{register, run, finish, cancel}`, `QueryPool::submit`, `super::diff::valid_repo_id`, `ChannelConfig::test_diff_deadline`, `McpCursors` (como patrón), `MAX_DIVERGENCE_WALK`, `CommitCountView`, `gitraptor_api::{Actor, Untrusted, UntrustedName}` y el brazo `methods::GRAPH_LANES` de `conn.rs`.
   1.1 ⛔1.1 Si falta uno o cambió de nombre, parar y avisar al orquestador; no recrearlo aquí.
2. Declarar los tipos de § Tipos y datos compartidos con `Serialize, Deserialize, JsonSchema`, `deny_unknown_fields` en los structs y `rename_all = "kebab-case"` en los enums; `LogOutcome`, `TrackingCounts` y `RefsOutcome` con `tag = "state"`, como `DivergenceView`.
3. Declarar `REFS_LIST` en `methods/refs.rs` y `LOG_PAGE` en `methods/log.rs` con `method(NAME, false, false).since(CAPABILITIES_PROTOCOL)`; `GROUP` con `..Group::new("refs")` y `..Group::new("log")`, sin `errors` ni `error_block` (D1, D16).
4. Escribir los stubs: las funciones de `crates/git` devuelven `Err(ReadError::Unavailable("not implemented".into()))`; los `start` del canal devuelven `Err(ErrorObject::new(code::INTERNAL, "not implemented"))`; `LogCursors::mint` devuelve `None` y `LogCursors::get` devuelve `None`. Ningún `todo!()` ni `unimplemented!()`.
5. Añadir en `conn.rs` el campo `log_cursors: Arc<Mutex<super::history::cursor::LogCursors>>` junto a `queries`, inicializado con `Arc::default()` donde se construye `queries`, y justo después del brazo de `GRAPH_LANES` los brazos `methods::REFS_LIST => …super::refs::start(self.ctx, &self.queries, &self.outbox, request)` y `methods::LOG_PAGE => …super::history::start(self.ctx, &self.queries, &self.log_cursors, &self.outbox, request)`, con la misma forma que el de `GRAPH_LANES` (solo delegan y responden el `Err`).
6. Escribir los tests de § 9.4 en sus archivos, cada uno con su id en el **nombre de la función** (`ckp007_004_…`, `ckp007_fit_…`): los `verify` del contrato filtran por ese prefijo y un id solo en un comentario corre 0 tests. Commit de stubs y tests antes de la línea base.

> **Nota técnica.** Los tests de `crates/core/tests/` usan sockets Unix: `#![cfg(any(target_os = "macos", target_os = "linux"))]`, como `ts_ckp_006_diff_query.rs`. Repos con `gitraptor_testkit::Fixture` en directorios temporales; nunca este repo ni el perfil real (NFR-01). Preparar el fixture con el `git` del sistema (commits, ramas, `update-ref`) está permitido: es el test, no el código de producción.

- **Depende:** —
- **Refs:** D1, D2, D13, D14, D16; ADR-GRP-016; guía de extensión § Añadir un método
- **Aceptación:** `cargo test -p gitraptor-api` en verde (`architecture.rs`, `legacy_protocols.rs` y `ts_ckp_007_wire.rs` incluidos); `cargo test -p gitraptor-git --test ts_ckp_007_branches --test ts_ckp_007_history` y `cargo test -p gitraptor-core --test ts_ckp_007_query` compilan y fallan por «not implemented»
- **Guard ⛔1.1:** `cargo build -p gitraptor-core` en `main` antes de editar

### T002 — Listar las ramas con su seguimiento y su ahead/behind

**Objetivo.** `RepoReader::branch_list` devuelve ramas locales y remotas con nombre completo, punta, seguimiento y conteos, filtradas y acotadas. Fuera: worktree y agente (son del canal, T004).

**Ubicación.** `crates/git/src/branches.rs` (**MODIFY**)

**Pasos**
1. Leer `local_branches()` y `remote_branches()` y construir `GitBranch` con `name` = `refs/heads/<corto>` o `refs/remotes/<corto>`, `short` = el nombre corto, `kind` y `tip`.
2. Aplicar `name_contains` si viene: `short.to_lowercase().contains(&filtro.to_lowercase())`.
3. Ordenar locales antes que remotas y, dentro de cada grupo, por `name` en orden de bytes; `total` = las que pasan el filtro; quedarse con las primeras `max`.
4. Para cada local retenida: `branch_upstream(short)`; sin seguimiento → `tracking: None`. Con él, si el plazo ya pasó o `stop()` dice `true` → `TrackingState::NotCounted`; si `refs/remotes/<upstream>` no existe → `UpstreamMissing`; si no, `ahead_behind(local, remota, MAX_DIVERGENCE_WALK)` → `Counted`.
   4.1 ⛔4.1 Mirar plazo y `stop()` **antes** de cada `ahead_behind`, nunca a mitad: `ahead_behind` no tiene token y está acotado por `MAX_DIVERGENCE_WALK` por lado.

> **Nota técnica.** `remote_branches` ya quita `origin/HEAD` (`reader.rs:296-299`). `branch_upstream` devuelve el nombre corto de la remota (`origin/main`).

- **Depende:** T001
- **Refs:** D14; US-GRP-012
- **Aceptación:** `cargo test -p gitraptor-git --test ts_ckp_007_branches`
- **Guard ⛔4.1:** `ts_ckp_007_branches.rs` › `ckp007_003_past_deadline_branches_are_not_counted` (plazo ya vencido: ninguna rama sale `Counted` y todas las demás llegan)

### T003 — Recorrer una página de historial con salto, filtros y topes

**Objetivo.** `RepoReader::log_page` devuelve los commits de una página y dónde quedó el recorrido, sin leer nada fuera de lo alcanzable y sin correo.

**Ubicación.** `crates/git/src/history.rs` (**MODIFY**) · `crates/git/src/diff/commit.rs` (**MODIFY**)

**Pasos**
1. En `diff/commit.rs`, mover el cuerpo de `reachable` a `pub(crate) fn reached_from_shown_refs(&self, wanted: &[gix::ObjectId], deadline: Instant, stop: &dyn Fn() -> bool) -> Result<bool, ReadError>`; `reachable` llama a esa función con `limits.deadline`.
   1.1 ⛔1.1 Sin cambiar la regla: mismas puntas, `use_commit_graph(false)`, sin corte por fecha y nada del oid pedido leído antes del fin del recorrido (D5 de DS-TS-CKP-006).
2. Resolver la petición (`GitLogStart`): cada `GitRev::Ref` con `RefName::new` y `resolve_ref` (ausente → `Lookup::Missing`); cada `GitRev::Oid` con `is_full_oid` y `ObjectId::from_hex`. Si es la primera página y hay algún oid, `reached_from_shown_refs` sobre todos los oids pedidos; `false` → `Lookup::Missing`. Comprobar que la punta es un commit (`find_commit` tras saberla alcanzable); si no, `Missing`.
3. Si es una página siguiente (`resume: Some`), comparar cada ref resuelta con la punta fijada; distinta o ausente → `GitLogOutcome::TipMoved`, sin recorrer.
4. Recorrer desde la punta fijada: sin base `self.repo.rev_walk([tip])`, con base `self.only_in_walk(tip, hidden)`; los dos con `Sorting::ByCommitTime(CommitTimeOrder::NewestFirst)` (D8).
5. Saltar `posición` commits sin leer asunto ni autor; si el commit en `posición − 1` no es `last`, `TipMoved`.
6. Examinar: por cada commit leer padres, primera línea y nombre del autor (`commit.author()?.name`), cortar asunto y autor a 256 bytes en frontera de carácter, aplicar los filtros sobre el texto cortado (D10) y entregar si pasan, hasta `limit` entregados, `max_examined`, el plazo, `stop()` o `MAX_ANCESTRY_WALK` de posición.
   6.1 ⛔6.1 No usar `commit_identity` ni leer `email`: el tipo `GitLogCommit` no tiene ese campo y CKP007-FIT falla si aparece.
   6.2 ⛔6.2 Los filtros comparan con `str::contains` sobre `to_lowercase`; nunca una regex ni un glob.
7. Mirar plazo y `stop()` cada 64 commits, también durante el salto (D6, D12). Con `stop()` por cancelación, devolver `Cancelled`; el canal lo convierte en `query-cancelled` vía el token.
8. Calcular `has_more` mirando si el recorrido da un commit más tras la posición final (sin examinarlo) y devolver `posición`, `last` (oid del último commit consumido), `examined` y `cut`.

> **Nota técnica.** `Sorting::ByCommitTime` con la misma punta y el mismo grafo da el mismo orden entre llamadas, también con empates de fecha, porque gix desempata por orden de inserción en la cola; por eso el salto por posición reproduce la página anterior. Si un `commit-graph` se escribe entre dos páginas y cambia ese orden, el paso 5 lo detecta y la app vuelve a empezar.

- **Depende:** T001
- **Refs:** D5 a D12, D20; DS-TS-CKP-006 D5; DS-US-CKP-022 D4, D6, D7
- **Aceptación:** `cargo test -p gitraptor-git --test ts_ckp_007_history` y `cargo test -p gitraptor-git --test ts_ckp_006_commit_diff`
- **Guard ⛔1.1:** `ts_ckp_006_commit_diff.rs` › `ckp006_005_*` sigue en verde
- **Guard ⛔6.1:** `ts_ckp_007_boundary.rs` › `ckp007_fit_new_modules_never_spawn_parse_revspecs_nor_read_email` (T006)
- **Guard ⛔6.2:** `ts_ckp_007_history.rs` › `ckp007_007_pattern_characters_are_literal`

### T004 — Servir `refs.list` desde el pool

**Objetivo.** El daemon responde `refs.list` solo a quien pregunta, con worktree y agente por rama local.

**Ubicación.** `crates/core/src/channel/refs.rs` (**MODIFY**)

**Pasos**
1. En `start`, antes de encolar: decodificar `RefsListParams` (fallo → `invalid-params`); `valid_repo_id`; validar `name_contains` (1 a 256 bytes, sin C0, DEL ni C1).
2. Resolver el repo en `ctx.bus.snapshot()` con la regla de D16 (desconocido en `Observing` → `not-found`; si no, `repo-unavailable` como resultado, sin encolar lectura Git pero respondiendo por el pool para que el orden de respuestas sea el de siempre).
3. Con el repo listo, construir el mapa `nombre corto de rama → raíz del worktree` de los worktrees `Ready` con `HeadView::Branch`, y el mapa `raíz → actor` con `ctx.control.sessions_list(SessionsListParams { repo_id: Some(id), include_ended: false, limit: None })`, tomando la sesión de `started_utc_ms` menor por raíz; un error deja el mapa vacío (D15).
4. Registrar el token, encolar y en el trabajo: `RepoReader::open(common_dir, &ReaderOptions::default())`, `branch_list` con `MAX_REFS_PAGE`, el plazo de `REFS_DEADLINE_MS` (o `test_diff_deadline` en debug) y el token; mapear a `RefEntry` con `worktree` y `agent` de los mapas (solo locales).
5. Recortar por bytes: si la respuesta serializada pasa de `MAX_REFS_RESPONSE_BYTES − 256`, quitar ramas del final hasta que quepa, `has_more: true`, `cut: bytes`.
6. Registrar `refs_list` con `repo`, `ms`, `refs` y `cut` (D18).

- **Depende:** T002
- **Refs:** D2, D14, D15, D16, D17, D18
- **Aceptación:** `cargo test -p gitraptor-core --test ts_ckp_007_query refs`

### T005 — Guardar los cursores por conexión y servir `log.page` desde el pool

**Objetivo.** El daemon responde `log.page` con cursores que solo valen en la conexión que los recibió.

**Ubicación.**
- `crates/core/src/channel/history/cursor.rs` (**MODIFY**): `LogCursors`, `LogCursorEntry`; los tests unitarios viven en `cursor_tests.rs` (montado con `#[cfg(test)] #[path]`, firmado en el contrato)
- `crates/core/src/channel/history.rs` (**MODIFY**): `start`, el trabajo y el mapeo

**Pasos**
1. `LogCursors::mint(entry, now)`: 16 bytes de `getrandom::fill` en hex minúscula (32 caracteres); reintentar hasta 8 veces si choca; guardar al final y descartar del principio mientras haya más de `MAX_LOG_CURSORS`; `None` si `getrandom` falla. `get(id, now)`: la entrada si existe y `now − issued < LOG_CURSOR_TTL`; si no, `None` (D3).
2. En `start`, antes de encolar: decodificar `LogPageParams`; `valid_repo_id`; `limit` en 1..=`MAX_LOG_PAGE` (ausente → `DEFAULT_LOG_PAGE`); `rev` y `base` con D7 (forma; no existencia); filtros con D10; `cursor` con `^[0-9a-f]{32}$`. Cualquier fallo → `invalid-params`.
3. Con cursor: `get` sobre la tabla de la conexión; ausente o caducado → responder por el pool `restart {reason: expired}`. Presente con otros `repo_id`, `rev`, `base`, `text` o `author` → `invalid-params` (D4).
4. Resolver el repo con la regla de D16; registrar el token y encolar el trabajo con la tabla de cursores (`Arc`), los parámetros validados y la entrada del cursor si la hay.
5. En el trabajo: abrir el lector, llamar a `log_page` con `GitLogLimits { limit, max_examined: MAX_LOG_EXAMINED, max_summary_bytes: 256, max_author_bytes: 256, max_parents: 16, deadline }` y mapear: `Missing` → `not-found`; `TipMoved` → `restart {tip-moved}`; `ReadError::InvalidInput` → `invalid-params`; otro error → `INTERNAL "log failed"`.
6. Recortar por bytes como `refs.list` (`MAX_LOG_RESPONSE_BYTES`); si se quitan commits, la posición del cursor pasa a `GitLogCommit.position` del último entregado (la posición del recorrido tras consumirlo, también con filtros) y su oid pasa a `last`, y `cut: bytes`.
7. Si `has_more`, emitir el cursor siguiente con `mint` (posición, último consumido, `examined_total`, puntas fijadas, parámetros); si `mint` da `None`, responder la página con `has_more: true`, sin cursor y `cut` sin cambiar (la app vuelve a empezar).
   7.1 ⛔7.1 Bloquear la tabla solo para `get` y `mint`, nunca durante el recorrido: el hilo de la conexión la consulta mientras el pool trabaja.
8. Registrar `log_page` con `repo`, `ms`, `commits`, `examined`, `cut` y `resumed` (D18).

> **Nota técnica.** La tabla es `Arc<Mutex<_>>` porque `start` corre en el hilo de la conexión y `mint` en el hilo `raptor-query`; `McpCursors` vive dentro del hilo de la conexión y no lo necesita.

- **Depende:** T003
- **Refs:** D3 a D7, D12, D13, D16, D17, D18
- **Aceptación:** `cargo test -p gitraptor-core --test ts_ckp_007_query log` y los tests unitarios de `cursor.rs` (`cargo test -p gitraptor-core --lib channel::history::cursor`)
- **Guard ⛔7.1:** `ts_ckp_007_query.rs` › `ckp007_009_second_query_is_busy_at_once` (la segunda petición de la misma conexión responde `query-busy` mientras la primera está retenida en el `QueryGate`)

### T006 — Fijar la frontera con CKP007-FIT, el canario, los secretos y el banco

**Objetivo.** Que un cambio futuro no pueda abrir un proceso, un revspec o el correo del autor en estos módulos, y que el rendimiento quede medido en release.

**Ubicación.**
- `crates/core/tests/ts_ckp_007_boundary.rs` (**CREATE**)
- `crates/core/benches/log_page.rs` (**CREATE**)
- `crates/core/Cargo.toml` (**MODIFY**): `[[bench]] name = "log_page"`, `harness = false`

**Reglas**
- `ts_ckp_007_boundary.rs` copia el lector de fuentes de producción de `ts_ckp_006_boundary.rs` (sin `tests/`, `*_tests.rs` ni `#[cfg(test)]`), recorre los archivos de D19 y falla con la ruta y el token si aparece uno de su lista; otro test falla si alguno de esos archivos no existe (que no pase en vacío).
- El canario (CKP007-011) y los secretos (CKP007-012) viven en `ts_ckp_007_query.rs` (T001) y se ponen en verde aquí si T004 y T005 no los cerraron.
- El banco usa el repo `H` de `gitraptor_testkit::repogen` (100K commits, INF-GRP-002) con 500 ramas creadas por el banco; mide `branch_list` y `log_page` (primera página de 50 sin filtro, página a 90.000 commits de la punta, búsqueda sin resultados) e imprime p50 y p95.

- **Depende:** T004, T005
- **Refs:** D6, D12, D18, D19; NFR-05; INF-GRP-002; ADR-GRP-009 Validación 7
- **Aceptación:** `cargo test -p gitraptor-core --test ts_ckp_007_boundary` y `cargo bench -p gitraptor-core --bench log_page` dentro de § Valores numéricos

### T007 — Cerrar la ficha y apuntar las historias de la app al contrato

**Objetivo.** La ficha y su DS pasan a `implemented`, y las historias dueñas saben qué métodos consumir.

**Ubicación.**
- `docs/requirements/features/cockpit/technical-stories/TS-CKP-007-ramas-y-commits-paginados.md` (**MODIFY**)
- `docs/requirements/features/cockpit/dev-specs/TS-CKP-007-ramas-y-commits-paginados.md` (**MODIFY**)

**Reglas**
- `implemented` solo con CKP007-001 a CKP007-013 en verde en CI y el banco medido.
- No se edita `docs/ARTIFACTS.md` a mano.
- Anotar en el PR, sin editarlas, que US-DSK-012, US-DSK-017 y US-DSK-005 pueden consumir `refs.list` y `log.page` (sus DS son de otra rama).

- **Depende:** T006
- **Refs:** TS-CKP-007 § Plan de Verificación
- **Aceptación:** `cargo fmt --all --check` y `cargo clippy --workspace --exclude gitraptor-desktop --all-targets -- -D warnings` en local; la suite completa la corre el CI

---

> Las secciones siguientes son de referencia: se abren desde la tarea que las cita.

## Estructura de ficheros

```text
crates/
├── api/src/
│   ├── lib.rs                           ← MODIFY  (2 líneas `pub mod`)
│   ├── refs.rs                          ← CREATE  (D14)
│   ├── history.rs                       ← CREATE  (D3, D9, D12, D13)
│   └── methods/
│       ├── mod.rs                       ← MODIFY  (`mod`, `pub use`, `GROUPS`; ADR-GRP-016)
│       ├── refs.rs                      ← CREATE  (D1)
│       └── log.rs                       ← CREATE  (D1)
├── api/tests/
│   ├── legacy_protocols.rs              ← MODIFY  (2 nombres en AFTER_FREEZE_FULL)
│   └── ts_ckp_007_wire.rs               ← CREATE
├── git/src/
│   ├── lib.rs                           ← MODIFY  (2 líneas `pub mod`)
│   ├── branches.rs                      ← CREATE  (D14)
│   ├── history.rs                       ← CREATE  (D5 a D12)
│   └── diff/commit.rs                   ← MODIFY  (D20: extraer `reached_from_shown_refs`)
├── git/tests/
│   ├── ts_ckp_007_branches.rs           ← CREATE
│   └── ts_ckp_007_history.rs            ← CREATE
├── core/src/channel/
│   ├── mod.rs                           ← MODIFY  (2 líneas `mod`)
│   ├── conn.rs                          ← MODIFY  (campo `log_cursors` y 2 brazos que delegan)
│   ├── refs.rs                          ← CREATE  (D14 a D18)
│   ├── history.rs                       ← CREATE  (D3 a D18)
│   └── history/cursor.rs                ← CREATE  (D3, con sus tests unitarios)
├── core/tests/
│   ├── ts_ckp_007_query.rs              ← CREATE
│   └── ts_ckp_007_boundary.rs           ← CREATE  (D19)
├── core/benches/log_page.rs             ← CREATE
└── core/Cargo.toml                      ← MODIFY  ([[bench]])
```

`← CREATE`: fichero nuevo. `← MODIFY`: fichero existente. Los archivos compartidos (`lib.rs`, `methods/mod.rs`, `channel/mod.rs`, `conn.rs`, `legacy_protocols.rs`, `Cargo.toml`) solo reciben líneas de registro (ADR-GRP-016, guía de extensión).

---

## Contratos compartidos

### Tipos y datos compartidos

```rust
// crates/api/src/refs.rs (CREATE)
pub const MAX_REFS_PAGE: u32 = 500;
pub const MAX_REFS_FILTER_BYTES: usize = 256;
pub const REFS_DEADLINE_MS: u64 = 2_000;                 // el valor de DIFF_DEADLINE_MS
pub const MAX_REFS_RESPONSE_BYTES: usize = 768 * 1024;

pub struct RefsListParams { pub repo_id: String,
                            #[serde(default)] pub name_contains: Option<String> }
pub struct RefsList { pub computed_at_utc_ms: i64, pub outcome: RefsOutcome }
#[serde(tag = "state")]
pub enum RefsOutcome {
    Listed { refs: Vec<RefEntry>, total: u32, has_more: bool,
             #[serde(default, skip_serializing_if = "Option::is_none")] cut: Option<RefsCut> },
    RepoUnavailable {},
}
pub enum RefsCut { Count, Bytes }
pub enum RefKind { Local, Remote }
pub struct RefEntry {
    pub name: UntrustedName,                 // nombre completo: refs/heads/x o refs/remotes/o/x
    pub kind: RefKind,
    pub tip: String,                         // oid completo
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracking: Option<Tracking>,          // solo locales con branch.<x>.remote/merge
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<Untrusted>,         // raíz del worktree que la tiene sacada
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<gitraptor_api::Actor>, // sesión presente más antigua de ese worktree (D15)
}
pub struct Tracking { pub upstream: UntrustedName, pub counts: TrackingCounts }  // upstream corto: origin/main
#[serde(tag = "state")]
pub enum TrackingCounts { Counted { ahead: CommitCountView, behind: CommitCountView },
                          UpstreamMissing, NotCounted }

// crates/api/src/history.rs (CREATE)
pub const DEFAULT_LOG_PAGE: u32 = 50;
pub const MAX_LOG_PAGE: u32 = 200;
pub const MAX_LOG_EXAMINED: u32 = 10_000;
pub const MAX_LOG_SUMMARY_BYTES: usize = 256;
pub const MAX_LOG_AUTHOR_BYTES: usize = 256;
pub const MAX_LOG_FILTER_BYTES: usize = 256;
pub const MAX_LOG_PARENTS: usize = 16;
pub const MAX_LOG_REF_BYTES: usize = 1_024;
pub const LOG_CURSOR_LEN: usize = 32;                     // hex minúscula
pub const MAX_LOG_CURSORS: usize = 8;                     // por conexión
pub const LOG_CURSOR_TTL_MS: u64 = 600_000;               // 10 minutos
pub const LOG_DEADLINE_MS: u64 = 2_000;
pub const MAX_LOG_RESPONSE_BYTES: usize = 768 * 1024;

pub enum LogRev { Ref(String), Oid(String) }              // {"ref": "..."} | {"oid": "..."}
pub struct LogPageParams {
    pub repo_id: String,
    pub rev: LogRev,
    #[serde(default)] pub base: Option<LogRev>,
    #[serde(default)] pub text: Option<String>,
    #[serde(default)] pub author: Option<String>,
    #[serde(default)] pub limit: Option<u32>,
    #[serde(default)] pub cursor: Option<String>,
}
pub struct LogPage { pub computed_at_utc_ms: i64, pub outcome: LogOutcome }
#[serde(tag = "state")]
pub enum LogOutcome {
    Page { commits: Vec<LogCommit>, examined: u32, examined_total: u64, has_more: bool,
           #[serde(default, skip_serializing_if = "Option::is_none")] cut: Option<LogCut>,
           #[serde(default, skip_serializing_if = "Option::is_none")] next_cursor: Option<String> },
    Restart { reason: RestartReason },
    RepoUnavailable {},
}
pub enum LogCut { Examined, Time, WalkLimit, Bytes }
pub enum RestartReason { Expired, TipMoved }
pub struct LogCommit {
    pub oid: String,
    pub parents: Vec<String>,                // como mucho MAX_LOG_PARENTS
    pub parents_total: u32,
    pub summary: Untrusted,                  // ≤ 256 bytes
    pub author: UntrustedName,               // solo el nombre, ≤ 256 bytes; nunca correo
    pub committed_utc_ms: i64,
}
```

`CommitCountView` y `MAX_DIVERGENCE_WALK` son los de `gitraptor_api::messages`; `Untrusted`, `UntrustedName` y `Actor`, los de la raíz del crate. Ningún tipo lleva correo, cuerpo de mensaje, committer ni actor por commit (D9).

```rust
// crates/git/src/branches.rs (CREATE)
pub enum GitRefKind { Local, Remote }
pub enum TrackingState { Counted { ahead: Count, behind: Count }, UpstreamMissing, NotCounted }
pub struct GitBranch { pub name: String, pub short: String, pub kind: GitRefKind, pub tip: String,
                       pub tracking: Option<(String, TrackingState)> }   // (upstream corto, estado)
pub struct GitBranchList { pub branches: Vec<GitBranch>, pub total: usize }

// crates/git/src/history.rs (CREATE)
pub enum GitRev { Ref(String), Oid(String) }
pub struct GitLogStart { pub rev: GitRev, pub base: Option<GitRev> }
pub struct GitLogResume { pub tip: String, pub hidden: Option<String>, pub position: u64, pub last: Option<String> }
pub struct GitLogFilter { pub text: Option<String>, pub author: Option<String> }   // ya en minúsculas
pub struct GitLogLimits { pub limit: usize, pub max_examined: usize, pub max_summary_bytes: usize,
                          pub max_author_bytes: usize, pub max_parents: usize, pub deadline: std::time::Instant }
pub struct GitLogCommit { pub id: String, pub parents: Vec<String>, pub parents_total: usize,
                          pub summary: String, pub author: String, pub committed_s: i64,
                          pub position: u64 }   // posición del recorrido tras consumir este commit; sin correo
pub enum GitLogCut { Examined, Time, WalkLimit }
pub struct GitLogPage { pub commits: Vec<GitLogCommit>, pub tip: String, pub hidden: Option<String>,
                        pub position: u64, pub last: Option<String>, pub examined: usize,
                        pub has_more: bool, pub cut: Option<GitLogCut> }
pub enum GitLogOutcome { Page(GitLogPage), TipMoved, Cancelled }

// crates/core/src/channel/history/cursor.rs (CREATE)
pub(in crate::channel) struct LogCursorEntry {
    pub repo_id: String, pub params: LogKey,           // rev, base, text, author tal como llegaron
    pub tip: String, pub hidden: Option<String>,       // puntas fijadas (D5)
    pub position: u64, pub last: Option<String>, pub examined_total: u64,
    pub issued: std::time::Instant,
}
pub(in crate::channel) struct LogKey { pub rev: LogRev, pub base: Option<LogRev>,
                                       pub text: Option<String>, pub author: Option<String> }
#[derive(Default)]
pub(in crate::channel) struct LogCursors { entries: std::collections::VecDeque<(String, LogCursorEntry)> }
```

### Ciclos de vida (DI)

_No aplica — Rust sin contenedor de dependencias._ `LogCursors` vive en un `Arc<Mutex<_>>` por conexión (campo de `Connection` en `conn.rs`), muere con ella y nunca se persiste. Las dos consultas usan el `QueryPool` de `ServerCtx` y la `QueryTable` de la conexión; no añaden hilos.

### Firmas del stack

```rust
// crates/git/src/branches.rs
impl RepoReader {
    pub fn branch_list(&self, name_contains: Option<&str>, max: usize, deadline: Instant,
        stop: &dyn Fn() -> bool) -> Result<GitBranchList, ReadError>;
}

// crates/git/src/history.rs
impl RepoReader {
    /// Primera página con `resume: None`; siguientes con la entrada del cursor.
    pub fn log_page(&self, start: &GitLogStart, resume: Option<&GitLogResume>, filter: &GitLogFilter,
        limits: &GitLogLimits, stop: &dyn Fn() -> bool)
        -> Result<Lookup<GitLogOutcome>, ReadError>;   // Lookup de gitraptor_git::diff (D7)
}

// crates/git/src/reader.rs (existente, sin cambios; D8)
impl RepoReader {
    pub(crate) fn only_in_walk(&self, tip: gix::ObjectId, hidden: gix::ObjectId)
        -> gix::revision::walk::Platform<'_>;
}

// crates/git/src/diff/commit.rs (D20)
impl RepoReader {
    pub(crate) fn reached_from_shown_refs(&self, wanted: &[gix::ObjectId], deadline: Instant,
        stop: &dyn Fn() -> bool) -> Result<bool, ReadError>;
}

// crates/core/src/channel/history/cursor.rs
impl LogCursors {
    pub(in crate::channel) fn mint(&mut self, entry: LogCursorEntry, now: Instant) -> Option<String>;
    pub(in crate::channel) fn get(&self, id: &str, now: Instant) -> Option<&LogCursorEntry>;
}

// crates/core/src/channel/refs.rs
pub(super) fn start(ctx: &ServerCtx, queries: &QueryTable, outbox: &Arc<Outbox>,
    request: &Request) -> Result<(), ErrorObject>;

// crates/core/src/channel/history.rs
pub(super) fn start(ctx: &ServerCtx, queries: &QueryTable, cursors: &Arc<Mutex<cursor::LogCursors>>,
    outbox: &Arc<Outbox>, request: &Request) -> Result<(), ErrorObject>;
```

---

## Contrato de API

| Pieza | Nombre | Dónde | Notas |
|---|---|---|---|
| Método | `refs.list` | `methods/refs.rs`: `REFS_LIST` | `RefsListParams` → `RefsList`; fuera de orden; `mcp: false`, no reservado, `.since(CAPABILITIES_PROTOCOL)` |
| Método | `log.page` | `methods/log.rs`: `LOG_PAGE` | `LogPageParams` → `LogPage`; ídem |
| Código | — | — | ninguno nuevo (D16) |
| Capacidad | — | — | ninguna: se descubren por nombre en `hello.methods`; protocolo 9 sin cambio; contrato de la CLI sin cambio (D1) |

```json
→ {"jsonrpc":"2.0","id":71,"method":"log.page","params":{"repo_id":"r1","rev":{"ref":"refs/heads/main"},"text":"rounding","limit":50}}
← {"jsonrpc":"2.0","id":71,"result":{"computed_at_utc_ms":1796000000000,"outcome":{"state":"page",
    "commits":[{"oid":"3f1c…(40 hex)","parents":["9a0b…"],"parents_total":1,
    "summary":{"untrusted":"fix: rounding in invoices"},"author":{"untrusted":"claude-1"},
    "committed_utc_ms":1795990000000}],"examined":1200,"examined_total":1200,"has_more":false}}}
→ {"jsonrpc":"2.0","id":72,"method":"log.page","params":{"repo_id":"r1","rev":{"ref":"refs/heads/main"},"cursor":"0f3a…(32 hex)"}}
← {"jsonrpc":"2.0","id":72,"result":{"computed_at_utc_ms":1796000005000,"outcome":{"state":"restart","reason":"tip-moved"}}}
→ {"jsonrpc":"2.0","id":73,"method":"refs.list","params":{"repo_id":"r1","name_contains":"pagos"}}
← {"jsonrpc":"2.0","id":73,"result":{"computed_at_utc_ms":1796000006000,"outcome":{"state":"listed","total":2,"has_more":false,
    "refs":[{"name":{"untrusted":"refs/heads/feat-pagos"},"kind":"local","tip":"…","worktree":{"untrusted":"/w/pagos"},
    "agent":{"agent":{"kind":"claude-code","origin":"…"}},"tracking":{"upstream":{"untrusted":"origin/feat-pagos"},
    "counts":{"state":"counted","ahead":{"count":2,"exact":true},"behind":{"count":0,"exact":true}}}},
    {"name":{"untrusted":"refs/heads/feat-pagos-v2"},"kind":"local","tip":"…"}]}}}
```

La forma serializada exacta de `Untrusted` y `Actor` es la que ya tienen en el crate; los ejemplos solo ilustran.

### Forma del error y del cuerpo de respuesta

```json
// JSON-RPC 2.0 del canal (mismo sobre que diff.commit y graph.lanes)
{"jsonrpc":"2.0","id":71,"error":{"code":-32602,"message":"invalid params"}}      // campo de más, rev o filtro mal formado, limit fuera de rango, cursor mal formado o con otros parámetros
{"jsonrpc":"2.0","id":71,"error":{"code":<code::NOT_FOUND>,"message":"not found"}} // ref inexistente · oid inexistente, no alcanzable o no commit · repo desconocido con el motor observando · método no ofrecido al perfil mcp
```

`query-busy` y `query-cancelled` salen con la forma de DS-US-CKP-012 § Contrato de API. Ninguna respuesta de error repite la ref, el oid, el filtro ni el motivo interno. «Vuelve a empezar» y «repo no listo» no son errores: son `outcome` (D13, D16).

### Forma de la configuración

_No aplica — la entrega no añade configuración; los topes son constantes del contrato. El plazo de pruebas reutiliza `ChannelConfig.test_diff_deadline` (D17)._

### Valores numéricos

| Concepto | Valor | Fuente |
|---------|-------|--------|
| Commits por página (`limit`) | por defecto `50`, de `1` a `200` | D12 |
| Commits examinados por petición | `10.000` (`cut: examined`) | D12 |
| Plazo por petición (salto + examen, o listado de ramas) | `2.000 ms` | D12, D14; valor de `DIFF_DEADLINE_MS` |
| Posición máxima de una cadena de cursores | `2.000.000` (`MAX_ANCESTRY_WALK`) | D12 |
| Comprobación de plazo y cancelación | cada `64` commits | D12; `STOP_EVERY` de `lane.rs` |
| Asunto · nombre del autor | `256` bytes cada uno, en frontera de carácter | D9 |
| Padres listados por commit | `16`; `parents_total` dice el resto | D9 |
| Filtros (`text`, `author`, `name_contains`) | `1` a `256` bytes, sin C0, DEL ni C1 | D10, D14 |
| Ref de `rev` y `base` | `≤ 1.024` bytes, prefijo `refs/heads/` o `refs/remotes/` | D7 |
| Cursor | `32` caracteres hex en minúscula (16 bytes de `getrandom`) | D3, D4 |
| Cursores por conexión · vida | `8` (sale el más viejo) · `10 min` desde su emisión | D3 |
| Ramas por respuesta de `refs.list` | `500` (`cut: count`) | D14 |
| Respuesta serializada (las dos) | `≤ 768 KiB` (`cut: bytes`) | D12, D14 |
| Conteo ahead/behind por lado | `10.000` (`MAX_DIVERGENCE_WALK`) | D14 |
| Consultas en vuelo por conexión · cola global | `1` · `4` | D17; `QUERIES_PER_CONNECTION`, `QUERY_QUEUE` |
| Presupuesto en el repo de 100K commits (⚠️ **ASSUMPTION**, lo fija este plan; NFR-05 no da cifra) | primera página de 50 sin filtro p95 `≤ 300 ms`; página a 90.000 commits de la punta p95 `≤ 1.500 ms`; búsqueda sin resultados termina por `examined` o `time` en `≤ 2.100 ms` y lo dice; `refs.list` con 500 ramas p95 `≤ 1.000 ms` (las que no se cuentan a tiempo salen `not-counted`) | NFR-05; INF-GRP-002; ADR-GRP-011; T006 |

---

## Modelo de datos

_No aplica — solo lectura; nada se persiste. La tabla de cursores vive en memoria de la conexión (D3)._

---

## Estrategia de pruebas y cobertura

### 9.1 Pirámide de pruebas

| Tipo | Cantidad | Tareas dueñas | Herramientas | Cuándo |
|------|---------:|-------------|---------|------|
| Unit (tabla de cursores) | 1 | T005 | `cargo test -p gitraptor-core --lib` | PR gate |
| Contract (forma del cable) | 1 | T001 | `cargo test -p gitraptor-api --test ts_ckp_007_wire` | PR gate |
| Integration (lector Git) | 4 | T002, T003 | `cargo test -p gitraptor-git`, `Fixture` | PR gate |
| Integration (canal) | 7 | T004, T005 | `cargo test -p gitraptor-core`, arnés de `ts_ckp_006_diff_query.rs` | PR gate |
| Security | 3 | T005, T006 | canario de `gitraptor_testkit`, escaneo de perfil y logs | PR gate |
| Fitness (estático) | 1 | T006 | `ts_ckp_007_boundary.rs` | PR gate |
| Performance | 1 | T006 | `cargo bench -p gitraptor-core --bench log_page` (release) | manual / nightly |

### 9.2 Umbrales de cobertura

| Capa | Línea | Rama | Mutación | Camino crítico 100% |
|-------|-----:|-------:|---------:|:------------------:|
| `crates/git/src/history.rs` | — | — | — | ✅ salto y comprobación de `last`, filtros, `TipMoved` |
| `crates/core/src/channel/history/` | — | — | — | ✅ `get` con caducidad, comparación de parámetros, `mint` con tope |

El repo no mide cobertura por línea; el camino crítico lo cubren los tests nombrados en § 9.4.

### 9.3 Datos de prueba

- Builders / fixtures: `gitraptor_testkit::Fixture` y `Canary::arm` en directorios temporales. Repo con: dos ramas de agentes en worktrees enlazados con sesión, una rama suelta, `feat-pagos` y `feat-pagos-v2`, una rama con seguimiento remoto (`origin` local con `update-ref` de `refs/remotes/origin/*` y `branch.<x>.remote/merge`), una rama sacada en otro worktree sin sesión, un commit `fix: rounding in invoices` de autor «claude-1» con correo `claude-1@canary.invalid`, un commit con «Co-Authored-By: Claude» de autor «Ana Pérez», un merge, un commit huérfano sin ref y un blob suelto; rama de 1.000 commits y otra de 25.000 sin la palabra buscada (generadas con `fast-import` en el fixture).
- Multi-tenant data: dos conexiones al mismo daemon (el cursor de una no vale en la otra; la respuesta no llega a la otra).
- PII / PHI: el correo del autor como canario: no aparece en ninguna respuesta, log ni archivo del perfil.
- Time / clock: plazo forzado con `ChannelConfig.test_diff_deadline`; caducidad del cursor con el `now` inyectado de `LogCursors::get` (test unitario).
- Nunca este repo ni el perfil real (NFR-01).

### 9.4 Comportamientos críticos verificados

- [ ] CKP007-001 Contrato: `refs.list` y `log.page` en `hello.methods` de TUI y app y no en `raptor-mcp`; una conexión de perfil `mcp` que los invoca recibe `not-found`; un campo de más (incluido `agent` y `path`) es `invalid-params` — `ts_ckp_007_query.rs` › `ckp007_001_*` y `legacy_protocols.rs`
- [ ] CKP007-002 Parámetros: ref sin prefijo `refs/heads/` ni `refs/remotes/`, `HEAD~1`, `main^`, `@{-1}`, `:/x`, oid abreviado o en mayúsculas, `limit` 0 o 201, filtro vacío, de 257 bytes o con control, cursor de 31 o 33 caracteres o en mayúsculas, y cursor con otro `rev` o `text` → `invalid-params` — `ts_ckp_007_query.rs` › `ckp007_002_*`
- [ ] CKP007-003 Ramas: el repo de § 9.3 lista todas, locales antes que remotas y por nombre; la rama sacada en otro worktree lleva su `worktree`; la de un worktree con sesión lleva su `agent`; la de seguimiento lleva `ahead`/`behind`; `"pagos"` y `"PAGOS"` traen `feat-pagos` y `feat-pagos-v2` (US-DSK-017, escenario 2); 501 ramas → 500, `total: 501`, `has_more`, `cut: count`; plazo vencido → `not-counted` — `ts_ckp_007_branches.rs` › `ckp007_003_*` y `ts_ckp_007_query.rs` › `ckp007_003_*`
- [ ] CKP007-004 Páginas: recorrer la rama de 1.000 commits en páginas de 50 da cada commit una vez, `committed_utc_ms` no creciente, la última con `has_more: false` y sin cursor; repetir una página con el mismo cursor da la misma página — `ts_ckp_007_history.rs` y `ts_ckp_007_query.rs` › `ckp007_004_*`
- [ ] CKP007-005 Cursor: mover la punta de la rama o de la base entre páginas → `restart {tip-moved}`; el cursor de otra conexión, uno con un carácter cambiado y el primero tras emitir 9 → `restart {expired}`; un cursor de más de 10 minutos → `None` en `get` (unitario) — `ts_ckp_007_query.rs` › `ckp007_005_*` y `history/cursor.rs` Además, un cursor de más de 10 minutos ya no se admite: test unitario en `crates/core/src/channel/history/cursor_tests.rs` (reloj inyectado).
- [ ] CKP007-006 Rango y alcanzabilidad: `base..rama` trae tantos commits como el `ahead` del worktree en `engine.snapshot` y como `total` del carril de `graph.lanes`; un oid huérfano, un blob, un oid de otro repo y un oid inexistente responden el mismo `not-found` con el mismo mensaje — `ts_ckp_007_query.rs` › `ckp007_006_*`
- [ ] CKP007-007 Filtro: `"rounding"` encuentra `fix: rounding in invoices` con autor «claude-1» y sin campo de actor (US-DSK-017, escenario 1); `"CLAUDE-1"` en `author` lo encuentra; `".*[("` se busca literal; con texto y autor se exigen los dos; ninguna respuesta contiene `@canary.invalid` — `ts_ckp_007_history.rs` › `ckp007_007_*` y `ts_ckp_007_query.rs` › `ckp007_007_*`
- [ ] CKP007-008 Topes: `"kubernetes"` en la rama de 25.000 → primera respuesta `commits: []`, `examined: 10000`, `cut: examined`, `has_more`, cursor; siguiendo los cursores se llega a `has_more: false` con `examined_total: 25000` (US-DSK-017, escenario 3); con plazo forzado → `cut: time` y cursor; 200 commits con asuntos de 256 bytes de controles → respuesta ≤ 768 KiB — `ts_ckp_007_query.rs` › `ckp007_008_*` Con D9 y D12 el `cut: bytes` de `log.page` no se alcanza (200 commits de ≤ 256 + 256 bytes no llegan a 768 KiB): el recorte de T005 paso 6 es una defensa y el contrato solo mide el tope, no el corte.
- [ ] CKP007-009 Cancelación y cola: `query.cancel` sobre un `log.page` en vuelo → `query-cancelled`; una segunda consulta de la misma conexión → `query-busy` al momento — `ts_ckp_007_query.rs` › `ckp007_009_*`
- [ ] CKP007-010 Repo: `repo_id` mal formado → `invalid-params`; desconocido con el motor en `Observing` → `not-found`; repo no observado → `outcome: repo-unavailable` en los dos métodos — `ts_ckp_007_query.rs` › `ckp007_010_*`
- [ ] CKP007-011 Frontera (ADR-GRP-009 Validación 7): con `Canary::arm` en el repo, `refs.list` y `log.page` con filtros no disparan el canario — `ts_ckp_007_query.rs` › `ckp007_011_no_exec_*`
- [ ] CKP007-012 Secretos y logs: tras varias consultas, el perfil temporal y los logs no contienen el asunto, el autor ni el correo canario; las líneas `refs_list` y `log_page` solo llevan sus campos de D18; otra conexión no recibe la respuesta — `ts_ckp_007_query.rs` › `ckp007_012_*`
- [ ] CKP007-013 `Co-Authored-By`: el commit de «Ana Pérez» con «Co-Authored-By: Claude» no sale con `author: "claude"` y el cable no lleva actor (D11) — `ts_ckp_007_history.rs` › `ckp007_013_*`
- [ ] CKP007-FIT (test de T006; corre en la suite) Los módulos de D19 existen y no contienen ninguno de sus tokens — `ts_ckp_007_boundary.rs`
- [ ] CKP007-014 Rendimiento: el banco cumple § Valores numéricos en el repo de 100K commits, solo en release — `cargo bench -p gitraptor-core --bench log_page`

### 9.5 Plataformas

| Plataforma | Cómo se verifica | Pendiente |
|---|---|---|
| macOS | local y CI | — |
| Linux | CI `ubuntu-latest` | — |
| Windows | **Pendiente: etapa de validación multiplataforma** | Los tests del canal usan sockets Unix (`cfg(macos, linux)`); los del lector Git (`crates/git/tests/ts_ckp_007_*`) corren en todas, sin verificar aún en una máquina Windows real |

---

## Gate de seguridad

- Ref solo con prefijo `refs/heads/` o `refs/remotes/` y `RefName::new`; oid solo con `is_full_oid`; ningún revspec (D7, CKP007-002, CKP007-FIT).
- Un oid de partida o de exclusión se acepta con la alcanzabilidad de `diff.commit` y un solo `not-found` para todo lo que no llega (D7, D20, CKP007-006).
- Cursor como asa aleatoria en una tabla de la conexión: el de otra conexión, manipulado, caducado o descartado da el mismo `restart {expired}` (D3, D4, CKP007-005).
- Sin correo, cuerpo de mensaje ni committer en el cable; sin `commit_identity` en el código (D9, CKP007-007, CKP007-FIT).
- `Co-Authored-By` no se toma como agente (D11, CKP007-013).
- Ramas, asuntos, autores y rutas como `Untrusted`/`UntrustedName`; el daemon no sanea, saneamos en el cliente (SEC-12).
- Filtros literales, sin regex (D10, CKP007-007, CKP007-FIT).
- `mcp: false` en los dos; el perfil `mcp` recibe `not-found` (D2, CKP007-001).
- Sin proceso hijo, sin filtros de Git, sin escritura en el repo ni en el perfil; logs sin texto del repo ni del usuario (D18, CKP007-011, CKP007-012).
- Topes de página, examinados, tiempo y bytes; consulta en el pool con cancelación (D12, D17, CKP007-008, CKP007-009).

Corre `/security-review --scope devspec docs/requirements/features/cockpit/dev-specs/TS-CKP-007-ramas-y-commits-paginados.md` antes de mezclar.

---

## Fuera de alcance

| Ítem / no-objetivo | Historia que lo cubre | Gate (cómo se verifica) |
|----------------|--------------------|-------------------------|
| Búsqueda por ruta de archivo | US-DSK-017 (Requisitos Técnicos) | `LogPageParams` sin `path`; CKP007-001 lo rechaza |
| Actor por commit y filtro por agente | `graph.commit-actor` (motor-local, D7 de DS-US-CKP-022) | `LogCommit` sin `actor`; CKP007-001 rechaza `agent` |
| Vistas de historial, ramas y búsqueda en la app | US-DSK-012, US-DSK-017, US-DSK-005 | `git diff --stat` del PR sin `apps/desktop/` |
| Crear, cambiar o borrar ramas | US-DSK-012 | sin cambios en `crates/core/src/executor/` |
| Ahead/behind contra el remoto tras un fetch | US-DSK-015 | ningún `fetch` ni proceso (CKP007-FIT, CKP007-011) |
| Diff de un commit o entre dos | TS-CKP-006 (en `main`) | sin cambios en `crates/core/src/channel/diff/` |
| Grafo y ventana de 50 commits de la TUI | US-CKP-022 | `crates/git/src/lane.rs` y `crates/api/src/graph.rs` sin cambios |
| Índice persistente de búsqueda | Solo si el banco (CKP007-014) demuestra que el recorrido acotado no cumple NFR-05 | ningún archivo nuevo en el perfil |
| Orden topológico | — (decisión del PO de 2026-12-02) | CKP007-004 exige fecha de commit no creciente |

---

## Notas del autor

| ID | Nota | Acción | Owner |
|----|------|--------|-------|
| N1 | El escenario 1 de US-DSK-017 dice que el resultado sale «con su rama». `log.page` busca en un `rev`; la rama del resultado es la que la app pidió. Buscar en todas las ramas a la vez no está en la ficha y no se añade | Ninguna en esta DS; si UI-2 lo pide, sería una ficha nueva | PO |
| N2 | La guía de extensión dice «métodos sin `.since`», pero `graph.lanes` y los `diff.*` lo llevan (D14 de DS-US-CKP-022). Se sigue el precedente del código; la guía sigue desfasada | Anotarlo en el PR | Arquitecto |
| N3 | N3 de DS-TS-CKP-006 pedía alinear las puntas: `log.page` solo parte de refs de `refs.list` o de oids que alcanzan las puntas de `diff.commit` (D20), así que todo commit listado es uno que `diff.commit` acepta | Ninguna | — |
| N4 | El coste de una página siguiente crece con la profundidad (D6). El banco mide la página a 90.000; si un repo de más de 1M commits no cabe en el plazo, la página sale `cut: time` con cursor y la app puede seguir, pero la cadena no avanza. Es aceptable en NFR-05 (100K); más allá se abriría un TD | Revisar con el resultado de CKP007-014 | Arquitecto |
| N5 | El tipo `LogRev` usa la etiqueta externa de serde (`{"ref": …}` / `{"oid": …}`), distinta de las enumeraciones con `tag = "state"` del resto: es un parámetro, no un estado | Ninguna | — |

Implementado en: PR #__PR__. `refs.list` y `log.page` servidos por el motor (solo gitoxide, no ofrecidos al perfil mcp). La corrida de `/implement` no se certificó (modo rápido, bug P3 de nassa-core): los tests del contrato y el banco en release (repo H de 100K commits) se midieron a mano; la suite completa la corre el CI. Linux y Windows: pendiente de la etapa de validación multiplataforma.
