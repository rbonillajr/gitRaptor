---
id: TS-CKP-007
title: "Consulta de todas las ramas del repo y de los commits de cualquier rama, paginada y filtrable"
type: ts
status: implemented
feature: cockpit
domain: GRP
priority: high
complexity: medium
created: 2026-11-08
updated: 2026-12-03
blocked_by: [US-CKP-012, US-CKP-022]
related:
  adrs: [ADR-GRP-009, ADR-GRP-005, ADR-GRP-011, ADR-GRP-013, ADR-GRP-016, ADR-GRP-017, ADR-MCP-001, ADR-CKP-003]
  stories: [US-DSK-012, US-DSK-017, US-DSK-005, US-DSK-015, US-CKP-022, US-CKP-012, TS-CKP-006, US-GRP-012, US-GRD-018, US-GRD-019, INF-GRP-002]
  specs: [DS-TS-CKP-007]
ado:
  id: null
  url: null
tags: [cockpit, desktop, dep-dsk-3, consulta-bajo-demanda, ramas, historial, busqueda, paginacion, nfr-05, ui-2]
---

## TS-CKP-007: Consulta de todas las ramas del repo y de los commits de cualquier rama, paginada y filtrable

**Valor**: la app de escritorio ve todas las ramas del repo, no solo las de los agentes, recorre los commits de cualquiera de ellas por páginas y busca commits por texto o autor en un repo de 100K commits, siempre con lo que publica el motor.

> Enabler de DEP-DSK-3 ([contexto de desktop](../../desktop/context.md) § 8). **Decisión del orquestador (2026-11-08), validada por Arquitecto**: es trabajo del canal del motor, por eso lleva el slug CKP; sus historias dueñas son US-DSK-012 y US-DSK-017 (y US-DSK-005 cuando el grafo de UI-2 muestra todas las ramas). La búsqueda de commits es un filtro de esta misma consulta y la de ramas un filtro de la lista; la búsqueda de **rutas** tiene una sola dueña y va en los Requisitos Técnicos de US-DSK-017.

> **Revisión contra `main` (2026-12-02).** US-CKP-022 (`graph.lanes`), US-CKP-012 (`diff.worktree`, `query.cancel`) y TS-CKP-006 (`diff.commit`, `diff.between`, `diff.index`) están implementadas. Se comprobó en el código: `RepoReader::lane` (`crates/git/src/lane.rs`) exige merge-base, guarda solo los 50 primeros commits sin cursor, no lee autor y ordena por fecha de commit; el recorrido reutilizable es `RepoReader::only_in_walk(tip, hidden)` (`crates/git/src/reader.rs`, `pub(crate)`), el mismo que cuenta el ↑ del stream; `local_branches`, `remote_branches`, `branch_upstream` y `ahead_behind` ya existen en el lector; `graph.lanes` y los tres `diff.*` se declaran `method(NAME, false, false).since(CAPABILITIES_PROTOCOL)` y el canal los filtra por perfil en `offered` (`crates/core/src/channel/conn.rs`); `diff.commit` decide la alcanzabilidad desde las refs del repo sin oráculo de existencia (`crates/git/src/diff/commit.rs`); el actor por commit sigue sin publicarse (DS-US-CKP-022 D7, capacidad reservada `graph.commit-actor`).
>
> **Decisión del orquestador (2026-12-02), validada por PO**: se ajusta el alcance a lo que hay en `main`. (1) El orden de `log.page` es el de `graph.lanes`, del más reciente al más antiguo por fecha de commit (DS-US-CKP-022 D4), en lugar de "topológico y por fecha": un orden topológico exige recorrer la historia entera antes de la primera página y no cabe en NFR-05 con 100K commits. (2) El agente por commit sigue la regla de `graph.lanes`: "sin atribuir" hasta que motor-local publique la relación commit→evento detrás de `graph.commit-actor`; mientras tanto el filtro solo actúa por autor y el agente del escenario 1 de US-DSK-017 sale "sin atribuir", como en US-DSK-005 (D9 de su DS). La atribución de US-GRD-019 vive en los eventos (`raptor events`) y no se une commit a commit con la historia (DS-US-CKP-022 D7). (3) Por commit va el nombre del autor, nunca su correo (misma razón que D6 de DS-US-CKP-022: la flota se mira en pantalla compartida). Queda para el Arquitecto en la DS si el coautor declarado por el trailer `Co-Authored-By` (US-GRD-018) puede servir de agente del filtro.

> Dev Spec: [`dev-specs/TS-CKP-007-ramas-y-commits-paginados.md`](../dev-specs/TS-CKP-007-ramas-y-commits-paginados.md) — `DS-TS-CKP-007` (status: spec-ready, 2026-12-02; decisiones D1 a D20 del orquestador, validadas por Arquitecto; resuelve la pregunta del PO sobre `Co-Authored-By` en D11: el trailer no sirve de agente).

### Descripción

**Como** Arquitecto
**Quiero** dos consultas bajo demanda en el canal: la lista de ramas del repo (`refs.list`) y una página de commits de una rama o de un rango (`log.page`), con cursor y con filtro opcional por texto del mensaje y por autor
**Para** que UI-2 tenga ramas, historial y búsqueda por la frontera de solo lectura de ADR-GRP-009, con un tope por página que mantiene el repo de 100K commits dentro de NFR-05 y del presupuesto de ADR-GRP-011, sin que la app lea Git (Q-DSK-1)

### Alcance Técnico

- **Declarar** los métodos `refs.list` y `log.page` en sus módulos propios del contrato (ADR-GRP-016), con `method(NAME, false, false).since(CAPABILITIES_PROTOCOL)` como `graph.lanes` y los `diff.*`; ninguno se ofrece a `raptor-mcp` (BR-14, NFR-02).
- **Exponer** en `refs.list` todas las ramas locales y de seguimiento remoto del repo observado, con lo que ya lee el motor (`local_branches`, `remote_branches`, `branch_upstream`).
  - Por rama: nombre completo, oid de la punta, rama de seguimiento si la tiene, ahead/behind frente a ella (el `ahead_behind` de US-GRP-012), el worktree que la tiene sacada si hay uno y el agente de ese worktree si lo hay, tomados del mismo estado que publica `engine.snapshot`.
  - Filtro opcional por subcadena del nombre, aplicado en el daemon; tope de ramas por respuesta con "hay más".
- **Exponer** en `log.page` los commits alcanzables desde una rama o un oid, opcionalmente excluyendo lo alcanzable desde otro (rango `base..rama`), del más reciente al más antiguo por fecha de commit, el orden de `graph.lanes` (DS-US-CKP-022 D4).
  - Un oid de partida o de exclusión que ninguna ref del repo alcanza recibe la misma respuesta que uno inexistente, sin oráculo de existencia, con la regla de alcanzabilidad de `diff.commit` (TS-CKP-006).
  - Por commit: oid, padres, asunto (primera línea, hasta 256 bytes y como texto no confiable, como `graph.lanes`), nombre del autor sin correo y fecha; nunca el cuerpo completo del mensaje. El agente por commit sigue la regla de `graph.lanes`: "sin atribuir" hasta la capacidad `graph.commit-actor` (DS-US-CKP-022 D7).
  - Página con tope de commits y **cursor opaco** ligado a la conexión y al oid de partida; un cursor de otra conexión, caducado o de una punta que se movió se rechaza con "vuelve a empezar".
- **Filtrar** en `log.page` por texto del asunto y por nombre del autor, sin distinguir mayúsculas y tratado como literal (nunca patrón). El filtro por agente entra cuando exista `graph.commit-actor`.
  - El recorrido se corta por tope de commits examinados y de tiempo; la respuesta dice cuántos se examinaron y si quedan, para que la app diga "en qué se buscó" (US-DSK-017, escenario 3).
- **Calcular** las dos consultas con la lectura sin filtros de ADR-GRP-009 § 1, sin proceso hijo, en el pool de consultas de US-CKP-012 (`QueryPool` y `QueryTable` de `crates/core/src/channel/query.rs`, una consulta en vuelo por conexión), con `query.cancel`, `query-busy` y `query-cancelled`; un repo desconocido o no listo responde como `diff.worktree` (DS-US-CKP-022 D19). Ningún código de error nuevo si el resultado puede expresar el caso.
- **Reutilizar** el recorrido `RepoReader::only_in_walk(tip, hidden)` de US-CKP-022 para el rango `base..rama`, así el conjunto coincide con el ↑ del stream y con `graph.lanes`, con la misma política de `commit-graph`. `RepoReader::lane` no se reutiliza tal cual (exige merge-base, no pagina y no lee autor); `graph.lanes` y sus tipos no cambian.
- **Aplicar** la regla de perfil de `graph.lanes` y de `diff.*` (DS-US-CKP-022 G3, DS-TS-CKP-006 D9): el canal solo ofrece los métodos a conexiones de perfil completo (`offered`); una conexión de perfil `mcp`, incluida una ventana de la app que el daemon clasifica así, recibe `not-found`. El residuo G1 de DS-US-CKP-012 (una TUI lanzada por un agente tiene perfil completo) se acepta igual que allí.
- **Fuera de alcance**: la búsqueda de rutas de archivo (Requisitos Técnicos de US-DSK-017); el diff de un commit o entre dos (`diff.commit`, `diff.between`, TS-CKP-006, en `main`); el dibujo del grafo y la ventana de 50 commits de la TUI (US-CKP-022); el actor por commit (`graph.commit-actor`, motor-local); crear, cambiar o borrar ramas (US-DSK-012); el ahead/behind contra el remoto tras un fetch (US-DSK-015); un índice persistente de búsqueda, que solo se crearía si el banco demuestra que el recorrido acotado no cumple NFR-05.

### Plan de Verificación

#### Pruebas Automatizadas

- **Contrato**: `refs.list` y `log.page` en `hello.methods` de la TUI y de la app, no en `raptor-mcp`; una conexión de perfil `mcp` que los invoca recibe `not-found`; un campo de más o un cursor manipulado se rechazan.
- **Ramas**: en un repo temporal con ramas de agentes, una rama suelta, una rama de seguimiento remoto y una rama sacada en otro worktree, `refs.list` las trae todas con su worktree y su agente; el filtro "pagos" trae `feat-pagos` y `feat-pagos-v2` (US-DSK-017, escenario 2).
- **Páginas**: recorrer una rama de 1.000 commits por páginas da cada commit una vez y en orden; mover la punta entre páginas invalida el cursor con su motivo; el rango `base..rama` trae los mismos commits que cuenta el ↑ del stream; un oid que ninguna ref alcanza responde igual que uno inexistente.
- **Filtro**: "rounding" encuentra `fix: rounding in invoices` con su autor y el agente "sin atribuir" (US-DSK-017, escenario 1); ningún commit lleva el correo del autor; un texto con caracteres de patrón se busca literal; sin resultados, la respuesta dice cuántos commits se examinaron.
- **Frontera y secretos**: el repo canario de ADR-GRP-009 (Validación 7) sin marcador y sin procesos hijo; perfil y logs sin asuntos ni autores guardados.
- **Rendimiento**: en el repo de 100K commits de INF-GRP-002, primera página de `log.page` y `refs.list` con 500 ramas dentro de NFR-05; una búsqueda sin resultados termina por tope de tiempo y lo dice.

#### Verificación Manual / Sandbox

- Con la app en un repo de demo con varias ramas sin agente, recorrer el historial de una de ellas y buscar por mensaje y por autor; comparar con `git log --oneline`.
- Linux y Windows: **Pendiente: etapa de validación multiplataforma**.

Implementado en: PR #__PR__. `refs.list` y `log.page` servidos por el motor (solo gitoxide, no ofrecidos al perfil mcp). La corrida de `/implement` no se certificó (modo rápido, bug P3 de nassa-core): los tests del contrato y el banco en release (repo H de 100K commits) se midieron a mano; la suite completa la corre el CI. Linux y Windows: pendiente de la etapa de validación multiplataforma.
