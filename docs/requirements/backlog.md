# Product Backlog

> Índice maestro de GitRaptor. Agrupa las Épicas y, dentro de ellas, las Features. Cada Feature enlaza a su `context.md` en `docs/requirements/features/<feature>/`.
> Fuente del alcance: [BRD-GRP-001](../business/gitraptor-documento-de-negocio.md) § 6.
> Estado de cada ficha, por feature y por hito: [release-status.md](release-status.md), generado con `node tools/status/release-status.mjs` desde el frontmatter de las fichas (no se edita a mano; docs-lint falla si está desactualizado).
> Hitos y control de estado: [plan de releases](release-plan.md) (M1, M2, M2-UI, M3 y M4 = v0.1.0, con criterio de salida, avance y fecha estimada por velocidad real; propuesto el 2026-10-08, pendiente de la aprobación de Rene Bonilla).

---

## Epic: E-001 - MVP Fase 1: Cockpit + Time Machine + Guardrails (CLI/TUI + MCP)
**Status**: In Progress | **Value**: High
> Hipótesis: una persona que orquesta varios agentes de IA (en el MVP, Claude Code con soporte completo y el resto como "otro agente"; Q32, BRD v0.5) en paralelo sobre el mismo repo necesita **ver** qué hace cada agente, **deshacer** cualquier operación sin perder datos y **acotar** lo que los agentes pueden hacer con Git. Si el MVP lo resuelve desde la terminal y vía MCP, el usuario adopta GitRaptor en su día a día (ver KPIs en BRD § 9).

### Features

*   **F-001-01**: Motor local (BR-01, BR-02, BR-03)
    -   **Contexto**: [context.md](features/motor-local/context.md)
    -   **Historias**: [user-stories.md](features/motor-local/user-stories.md) (22 historias expandidas en `features/motor-local/user-stories/`: 16 del 2026-10-03, US-GRP-017 a 019 (recursos) del 2026-10-05 y US-GRP-020 a 022 (repos descubiertos y `raptor clone`) del 2026-10-07; ninguna bloqueada desde el 2026-10-04: US-GRP-013 y US-GRP-016 se desbloquearon al aceptarse ADR-GRP-007, que cierra P8)
    -   **Implementación (2026-10-08)**: US-GRP-001, 002, 004, 007, 009, 012, 017, 020 y 022 implementadas; TS-GRP-001 y 002 hechas; TS-GRP-003, TS-GRP-006 y TS-GRP-008 (PR #228, 2026-10-09) implementadas; TS-GRP-004, INF-GRP-001 a 004, TD-GRP-001, SPIKE-GRP-001 y SPIKE-GRP-002 implementadas en parte. Detalle y PR en la sección "Estado de la implementación" de cada ficha.
    -   **Status**: In Progress

*   **F-001-02**: Cockpit (BR-04, BR-05, BR-06, BR-07)
    -   **Contexto**: [context.md](features/cockpit/context.md) (reglas en [business-rules.md](features/cockpit/business-rules.md), 2026-10-04; decisiones Q-CKP-1 a Q-CKP-30 tomadas por el orquestador y validadas por PO y Arquitecto. Depende de 14 huecos del motor y de otras features, anotados como DEP-CKP-1 a DEP-CKP-14 sin aplicar; entre ellos SPIKE-CKP-001/ADR-CKP-001 (predicción de conflictos) y ADR-CKP-002 (catálogo y ejecutor de operaciones))
    -   **Historias**: [user-stories.md](features/cockpit/user-stories.md) (25 historias en `features/cockpit/user-stories/`, 2026-10-04, tras aprobar Rene Bonilla el requerimiento (marca del 2026-10-05), más US-CKP-025 (la TUI en un repo no observado) y US-CKP-026 (autoría del último commit en la flota) del 2026-10-07; 25 listas para Dev Spec y 1 bloqueada: US-CKP-023, la cola de confirmación, por US-GRD-015 y el factor fuera de banda de Q-GRD-19. DAG en olas con esqueletos US-CKP-001 (lectura) y US-CKP-014 (escritura))
    -   **Implementación (2026-10-08)**: US-CKP-001 y US-CKP-026 implementadas y US-CKP-025 en parte (y, desde el 2026-10-09, US-CKP-020 en parte: el rechazo en Windows del ejecutor, PR #220); TS-CKP-002, TS-CKP-004, TS-CKP-005 e INF-CKP-001 implementadas; desde el 2026-10-21, US-CKP-005 en parte (la TUI pequeña, sin color y en ASCII, con la ayuda `?`, PR #273); desde el 2026-10-21, US-CKP-003 (los estados del motor y de la conexión en la TUI, PR #282); desde el 2026-10-17, TS-CKP-003 (la capa del Cockpit en la decisión de Guardrails, PR #261), que desbloquea las escrituras gobernadas del Cockpit y del MCP; desde el 2026-10-28, TS-CKP-001 (PR-A #275 y PR-B #314: el predictor publica sus pares por el canal; pendiente la medición del banco en reposo); desde el 2026-11-04, US-CKP-007 y US-CKP-008 implementadas (frescura de la predicción, PR #339; alerta de conflicto nuevo, PR #340) y US-CKP-006 (la TUI muestra qué agentes van a chocar, con el panel ⚡/⚠, la fila en atención y la línea de límites, PR #320; el escenario 3, par contra la base confirmada, desde el 2026-11-09 con el PR #343). Detalle y PR en la sección "Estado de la implementación" de cada ficha. Desde el 2026-11-09, TS-CKP-011 implementada (PR #343): confirmar la base en runtime refresca la base publicada y replanifica el predictor; cierra el hueco G-B y el escenario 3 de US-CKP-006.
    -   **Deuda técnica (2026-11-21)**: [TD-CKP-001](features/cockpit/technical-stories/TD-CKP-001-cola-consultas-tests-inestables.md) (`implemented`, prioridad media): `query.cancel` responde antes de poner el token (carrera real del orden de respuestas) y el test de la cola sostiene el pool con una puerta de pruebas en vez de apostar a la velocidad del diff.
    -   **Status**: In Progress

*   **F-001-03**: Time Machine (BR-08, BR-09, BR-10)
    -   **Contexto**: [context.md](features/time-machine/context.md)
    -   **Historias**: [user-stories.md](features/time-machine/user-stories.md) (21 historias expandidas en `features/time-machine/user-stories/`, 2026-10-03; desde el 2026-10-04, 2 bloqueadas (US-TMC-011 por P17, US-TMC-020 por SPIKE-TMC-001) y 1 fuera del MVP (US-TMC-021, Fase 2), por decisiones de Rene Bonilla; desde el 2026-10-27, US-TMC-011 desbloqueada (P17 cerrada por Q50 de motor-local) y nueva US-TMC-024, solape de la restauración (TQ-18, D-TMC-30; Must, bloquea el cierre de M2))
    -   **Implementación (2026-10-08)**: US-TMC-001, 002, 004, 006, 009 (PR #212 y #219) 013 (PR #219) y 019 (PR #247; aviso de interrupción solo en la CLI, TUI y MCP pendientes en US-CKP-014 y US-MCP-012), 012 (PR #316, 2026-10-29, sin certificar), 011 (PR #325, 2026-11-08, parcial, sin certificar; la atribución bajo carga se arregló en TD-GRP-005, PR #333, 2026-11-09; su redo, con US-TMC-003), 003 (PR #335, 2026-11-09, sin certificar), 010 (PR #319, 2026-11-04, sin certificar) y TS-TMC-001 a 004 implementadas; SPIKE-TMC-001 hecho. Detalle y PR en la sección "Estado de la implementación" de cada ficha. TS-TMC-005 (PR #350, 2026-11-09, sin certificar): el undo de un agente tras Git crudo espera, con plazo propio, la captura que da su punto base B en vez de responder `overlap-unverified` de inmediato (pregunta de W120, #317).
    -   **Deuda técnica (2026-10-09)**: [TD-TMC-001](features/time-machine/technical-stories/TD-TMC-001-previo-hook-plazo-y-cupo-sin-atribuir.md) (`draft`, prioridad media, Dev Spec pendiente): plazo real, cupo barato y cubo "sin atribuir" acotado del previo de hook. Origen: revisiones de código y de seguridad del PR de US-TMC-005 (sin Critical ni High); debe cerrarse antes o dentro de US-GRD-017, porque con ella un `failed` deniega.
    -   **Deuda técnica (2026-11-08)**: [TD-TMC-002](features/time-machine/technical-stories/TD-TMC-002-captura-blobs-fuera-del-escritor.md) (`draft`, prioridad media, Dev Spec pendiente): sacar la fase de blobs de la captura continua del escritor del almacén para bajar su hashing a `background` (RES-06). Origen: ADR-GRP-015, Enmienda 2026-11-08; bloquea el `implemented` completo de TS-GRP-005.
    -   **Status**: In Progress

*   **F-001-04**: Guardrails (BR-11, BR-12, BR-13, BR-26)
    -   **Contexto**: [context.md](features/guardrails/context.md) (reglas en [business-rules.md](features/guardrails/business-rules.md), 2026-10-03)
    -   **Historias**: [user-stories.md](features/guardrails/user-stories.md) (19 historias en `features/guardrails/user-stories/`, 2026-10-04 y 2026-10-06; 18 listas y 1 bloqueada, US-GRD-016, por el MCP; desde el 2026-10-28, las 19 listas: US-GRD-016 se desbloquea con el Servidor MCP (ADR-MCP-001 aceptado, `safe_commit` en main, PR #289) y existen las Dev Specs DS-US-GRD-013, DS-US-GRD-016 y DS-US-CKP-019 (decisión del orquestador, 2026-10-28, validada por el PO). US-GRD-013 se construye ya y solo relajar con el factor espera a SPIKE-GRD-002 (fail-closed). US-GRD-018 (política de autoría de los commits) y US-GRD-019 (quién ejecutó frente a a nombre de quién entra) se añadieron el 2026-10-06 por BR-26 y D6 del BRD (decisión de Rene Bonilla); entran en el MVP, fuera de M1 (decisión del orquestador, 2026-10-06, validada por el PO). US-GRD-013 y US-GRD-015 se desbloquearon el 2026-10-04 al aceptarse ADR-GRD-008 (factor del SO de Q-GRD-19); su Dev Spec espera a SPIKE-GRD-002. ADR-GRP-005 a 013 y ADR-GRD-001 a 008 aceptados el 2026-10-04. Pendiente del PO: historia de la relajación personal pendiente (Q-GRD-32) y de la adopción del factor por D8, desinstalar y la excepción (OQ-GRD-008-3))
    -   **Implementación (2026-10-08)**: US-GRD-001, US-GRD-002, US-GRD-008, US-GRD-012 y US-GRD-019 implementadas y US-GRD-010 en parte (PR #217), US-GRD-003, US-GRD-004 (PR #201), US-GRD-005 y US-GRD-018 en parte; TS-GRD-001 e INF-GRD-001 implementadas y SPIKE-GRD-001 en parte. Detalle y PR en la sección "Estado de la implementación" de cada ficha.
    -   **Implementación (2026-10-21)**: US-GRD-007 implementada (PR #268, PR-A; PR #278, PR-B): permisos por operación (`allow`, `ask`, `deny`) con Git directo; `ask` solo deniega a los agentes (Q-GRD-46). PR-B verifica los escenarios 4 y 5 con `raptor guard confirm`.
    -   **Implementación (2026-10-21)**: US-GRD-014 implementada (PR #277): `raptor guard confirm` confirma la rama base y el suelo del equipo con plan, huella y ventana; Guardrails protege `guarded_base_branches()` también en modo degradado. Linux y Windows pendientes de la etapa de validación multiplataforma.
    -   **Implementación (2026-10-28)**: US-GRD-009 implementada (PR #296): `policies.diffSize` y `policies.commitFormat` evaluados en `reference-transaction` `prepared` (capacidad `guard.commit-policies`); cierra las filas 5 y 6 de US-GRD-010. Pendiente: coste D15, Linux/Windows reales (el escenario MCP se cierra en PR #313).
    -   **Implementación (2026-10-29)**: US-GRD-016 parcialmente implementada (PR #313, sin certificar): permisos en todos los planes del ejecutor, cuatro estados de protección (`guard.protection-layers`), `policy-denied` con nivel, filtro `layer` en `guard.log` y parte A de las políticas de commit por MCP. Pendiente: `diff-size` exacto por MCP (parte B), prueba de daemon de T007, Linux/Windows reales.
    -   **Implementación (2026-10-17)**: US-GRD-017 en parte (PR #260): sin punto previo, el rebase y el borrado de rama permitidos se deniegan (también en modo degradado); el escenario de la excepción lo cierra US-GRD-006 (PR #301).
    -   **Implementación (2026-10-28)**: US-GRD-006 en parte (PR #295, PR-A): contrato, normalización pura del argv y almacén de tokens de un solo uso, sin comportamiento observable; falta PR-B (daemon, plantilla 4, `raptor guard exec` y suites e2e).
    -   **Implementación (2026-10-28)**: US-GRD-006 completa (PR #301, PR-B): `raptor guard exec`, daemon, plantilla 4 del dispatcher, cliente del hook y suites e2e (escenarios 1 a 6 y suite de token de INF-GRD-001); cierra también el escenario de la excepción de US-GRD-017.
    -   **Deuda técnica (2026-10-08)**: [TD-GRD-001](features/guardrails/technical-stories/TD-GRD-001-dispatcher-plantilla-3-pre-push-toda-ref.md) (`implemented`, PR #249, prioridad alta): dispatcher plantilla 3 para evaluar el `pre-push` de toda ref empujada (tags, notes y demás refs no gobernadas). Residuo declarado `policy-reach` de DS-US-GRD-008; nota B1 del Arquitecto resuelta por el coordinador.
    -   **Status**: In Progress

*   **F-001-05**: Servidor MCP (BR-14, BR-15, BR-16)
    -   **Contexto**: [context.md](features/mcp/context.md) (reglas en [business-rules.md](features/mcp/business-rules.md), 2026-10-04; decisiones Q-MCP-1 a Q-MCP-31 tomadas por el orquestador y validadas por PO y Arquitecto. Cubre BR-14, BR-16 y NFR-02; BR-15 parcial por D2 (solo Claude Code). El MCP es cliente del daemon y comparte el catálogo de operaciones del Cockpit (DEP-CKP-7). Depende de 9 huecos anotados como DEP-MCP-1 a DEP-MCP-9 sin aplicar; entre ellos ADR-MCP-001 (contrato del MCP), ADR-CKP-002 (catálogo y ejecutor) y la enmienda de comandos reservados por el "confused deputy" de los hooks. Desbloquea US-GRD-016 cuando exista ADR-MCP-001)
    -   **Historias**: [user-stories.md](features/mcp/user-stories.md) (19 historias expandidas en `features/mcp/user-stories/`, 2026-10-04, en 5 olas según Q-MCP-19; requerimiento aprobado por Rene Bonilla el 2026-10-05. 18 esperan ADR-MCP-001 (bloqueo de arquitectura, DEP-MCP-1; US-MCP-002 solo espera DEP-MCP-3 y DEP-MCP-4); las escrituras esperan además ADR-CKP-002 (propuesto). Bloqueo de producto: US-MCP-014 por la cola de confirmación US-GRD-015. Desbloquean US-GRD-016)
    -   **Ampliación aprobada (2026-11-10, por Rene desde el menú)**: superficie para agentes según el enfoque que Rene aprobó el 2026-11-10 (guía para agentes, `raptor configure-agents`, contrato `--json` de la CLI y medición de MCP frente a CLI). Reglas BR-MCP-WF-008 y BR-MCP-CONS-007 a 010 en [business-rules.md](features/mcp/business-rules.md), alcance y preguntas P-MCP-32 a 38 en [context.md](features/mcp/context.md#ampliación-propuesta-2026-11-10-superficie-para-agentes), inventario en [research/inventario-json-cli-2026-11.md](features/mcp/research/inventario-json-cli-2026-11.md). Historias US-MCP-020 a 026 escritas el 2026-11-10 (de 19 a 26 en el [índice](features/mcp/user-stories.md)). Prioridad e hito decididos por Rene (P-MCP-32): Must en M3 = US-MCP-020 (guía para agentes) y US-MCP-023 (`--json` estable y versionado); Should en M4 = US-MCP-021 y 022 (`configure-agents` y respeto de archivos del usuario, juntas) y US-MCP-025 (uso por canal); Could después de v0.1.0 = US-MCP-024 (conflictos por CLI) y US-MCP-026 (comparación por tarea). Ninguna en M2; Codex y Cursor después de v0.1.0 (D2)
    -   **Tope de worktrees por agente (2026-11-21)**: [US-GRP-024](features/mcp/user-stories/US-GRP-024-tope-de-worktrees-por-agente.md) (`ready`, Must, M3), abierta por el hallazgo H-01 (Alto) del security-review de DS-US-MCP-019: 8 worktrees por sesión de agente y repo, 32 de agentes por repo y suelo de espacio libre. `blocked_by: [US-MCP-019]` y criterio 12 de salida de M3 en el [plan de releases](release-plan.md). Decisión del orquestador (2026-11-21), validada por PO
    -   **Implementación (2026-10-08)**: US-MCP-001, 002, 003, 005 y 008 implementadas; US-MCP-004 implementada (#216 y, para la base "pendiente de confirmar", el PR de US-GRD-014 del 2026-10-21; Linux y Windows pendientes, XP-39); INF-MCP-001 parcialmente (#224: corpus, arnés y gate; casos de herramientas futuras pendientes); US-MCP-013 parcialmente (#267: contrato y ejecutor hechos; aceptación de extremo a extremo en US-MCP-009); US-MCP-009 y US-MCP-010 parcialmente (2026-10-27, PR #289: `safe_commit` y sus rutas hechos; abiertos US-MCP-007 y US-MCP-011, que se liberan con ellas, y Linux y Windows, XP-47 y XP-46). US-MCP-016 implementada (2026-11-08, PR #321, sin certificar: `check_conflicts`, con 15 casos nuevos en el corpus; Linux y Windows pendientes). US-MCP-019 implementada (2026-12-03, PR #391, sin certificar: `create_worktree` con la plantilla del desarrollador, 10 casos nuevos en el corpus; Linux y Windows pendientes, G1; L-02 del security-review a US-GRP-024). Detalle y PR en la sección "Estado de la implementación" de cada ficha.
    -   **Status**: In Progress

*   **F-001-06**: App de escritorio para novatos (BR-27, D7)
    -   **Contexto**: [context.md](features/desktop/context.md) (CTX-DSK-001; decisiones Q-DSK-7 a Q-DSK-20 aceptadas por Rene el 2026-11-08, en `ready`). La app (Tauri + React) es un cliente más del motor por el mismo canal que la TUI y la CLI; plataforma macOS en UI-1, Windows en M3.
    -   **Historias**: [user-stories.md](features/desktop/user-stories.md) (18 historias en `features/desktop/user-stories/`: UI-1 = US-DSK-001 a 008; UI-2 = US-DSK-009 a 018, con 009, 010, 012, 013 y 015 antes de v0.1.0). Diseño de UI-1: [design-flow.md](features/desktop/design/design-flow.md) (propuesta B1, "grafito glass").
    -   **Hito**: M2-UI, paralelo a M2 y sin bloquear su cierre ([release-plan.md](release-plan.md#hito-paralelo-m2-ui-app-de-escritorio-ui-1)). SPIKE-GRD-002 (macOS) se ejecuta ya, dentro de UI-1.
    -   **Pendiente de Rene**: comprar la cuenta de Apple Developer para v0.1.0 (Q-DSK-16).
    -   **Habilitadoras (2026-11-08)**: [technical-stories.md](features/desktop/technical-stories.md). TS-DSK-001 (andamiaje de `apps/desktop`, con Dev Spec `spec-ready`) y TS-DSK-002 (arranque del motor y binarios en el bundle, DEP-DSK-5); TS-DSK-003 (2026-11-09: primitivas del design system en `apps/desktop/src/ui` y catálogo solo de desarrollo, sin dependencias de UI nuevas; habilita US-DSK-003 a 008; Dev Spec `spec-ready`, Enmienda 2026-11-09 de ADR-GRP-003); SPIKE-DSK-001 (identidad firmada de la app) y SPIKE-DSK-002 (`open -a` lanzado por un agente); SPIKE-GRD-002 ampliado. Canal: TS-GRP-009 (clase `desktop` y perfil de lectura), TS-CKP-010 (agentes en vivo por repo) y, para UI-2, TS-CKP-006 a 009 (DEP-DSK-3 y DEP-DSK-4). NFR de la app: NFR-13. Desde el 2026-12-03, TS-CKP-007 implementada (PR #390): `refs.list` y `log.page` (ramas del repo y commits de cualquier rama, paginados y filtrables) para el árbol de commits de UI-2.
    -   **Status**: Ready. TS-DSK-001 implementada (PR #327); TS-DSK-003 (primitivas del design system y catálogo de desarrollo) implementada (PR #331); US-DSK-003 (estado del motor) implementada (PR #336); US-DSK-004 (flota en vivo) implementada (PR #341); US-DSK-008 (conflictos previstos) implementada (PR #345; falta la verificación manual en macOS); US-DSK-005 (grafo de carriles) implementada (PR #369; sin certificar; falta la verificación manual en macOS y G1/NFR-13.4); US-DSK-007 (bloqueo explicado) implementada (PR #348; falta la verificación manual en macOS y el glosario); US-DSK-001 (añadir un repo desde la app) parcial (PR #386; sin certificar; modo copy-only: faltan el factor del SO, T006 por G1/DEP-DSK-1, y la verificación manual en macOS); TS-DSK-002 parcial (PR #334: `raptor daemon ensure` y `BundleConnector`; faltan autoarranque, `.dmg` y verificación manual). Dev Specs `spec-ready` de TS-DSK-002, US-DSK-008, US-DSK-007 y US-DSK-005 (2026-11-09, en ese orden de implementación; US-DSK-005 construye ya su nivel 1 y espera a US-CKP-022 y US-CKP-012 para los commits); las demás historias, sin Dev Spec. DEP-DSK-3 a 7 cerradas; DEP-DSK-1 y 2 esperan a SPIKE-GRD-002 y SPIKE-DSK-001. Fecha central de M2-UI: 2026-12-22 ([release-plan.md](release-plan.md#hito-paralelo-m2-ui-app-de-escritorio-ui-1))
*   **F-001-07**: Ciclo de vida del worktree (BR-07, BR-14, BR-17, BR-19 parcial)
    -   **Contexto**: [context.md](features/worktree-lifecycle/context.md) (CTX-WTL-001, reglas BR-WTL-001 a 016). Crear el worktree de un agente con rama con nombre y artefactos copiados con copy-on-write desde una semilla quieta, lanzar Claude Code, ver su estado, descartar de forma reversible y registrar los worktrees que crea el propio agente. Extiende US-CKP-017, US-CKP-018 y US-MCP-019.
    -   **Historias**: [user-stories.md](features/worktree-lifecycle/user-stories.md) (13 historias, US-WTL-001 a 013: US-WTL-001 se partió en 001 y 013; 6 Must de M3, 4 Should de M4 y 3 Could posteriores a v0.1.0. Las enmiendas de BRD § 6.4, ADR-GRP-012 (hooks de worktree) y ADR-GRD-007 se aplicaron el 2026-11-10. El 2026-11-21 US-WTL-003 pasó a `ready` citando la enmienda de ADR-GRP-012 de los estados nuevos, que escribe el Arquitecto; y el descarte quedó con US-CKP-017 como base (`ready`, Dev Spec aprobada, `blocked_by: US-CKP-014`) y US-WTL-002 como delta sin repetirla: protección por los cinco estados, disco ganado, retención, restauración, ajenos y CLI)
    -   **Hito**: M3 (Must: `raptor new`, descarte reversible, estado del agente, worktrees de Claude Code) · M4 (Should: semilla mantenida, handoff, limpieza por política, hooks de setup aprobados) · después de v0.1.0 (Could: `land`, CI y PR por rama, puerto por worktree). Prioridades del coordinador por delegación de Rene, 2026-11-10.
    -   **Pendiente**: aprobar el requerimiento (Rene). Decididas el 2026-11-10 y sin aplicar: la enmienda de BRD § 6.4 (lanzar el agente a petición del humano) y la de ADR-GRP-012 (interceptar los eventos de worktree de Claude Code, a cargo del Arquitecto).
    -   **Status**: Ready (requerimiento aprobado por Rene el 2026-11-10; historias en `draft`/`ready`)

---

## Hito M1 — Dogfooding

**Status**: En curso — en validación (dogfooding) (2026-10-08) | **Valor**: High
> Hitos siguientes (M2, M3 y v0.1.0) y fecha estimada de cada uno: [plan de releases](release-plan.md).
> **Decisión de Rene Bonilla (2026-10-05)**: las próximas tandas se orientan a M1, el mínimo para usar GitRaptor a diario mientras se desarrolla GitRaptor con agentes. Le preocupa también que GitRaptor consuma los recursos del equipo del usuario. El alcance, el criterio de salida y el DAG son **decisión del orquestador (2026-10-05), validada por el PO y el Arquitecto** (ajustes al final). Las NFRs de recursos están en [non-functional.md](../architecture/non-functional.md) § Consumo de recursos y en [ADR-GRP-015](../architecture/decisions/ADR-GRP-015-consumo-recursos.md).

### Objetivo

Rene desarrolla GitRaptor a diario con varias sesiones de Claude Code en paralelo y, con GitRaptor, **ve** la flota en vivo, **deshace** lo que un agente rompa (también con Git crudo) y **no sufre** un force-push de un agente, sin notar que GitRaptor gasta recursos de su máquina.

### Criterio de salida

M1 termina cuando se cumplen los seis puntos, verificados en **macOS** (Linux y Windows: *Pendiente: etapa de validación multiplataforma*):

1. **Uso real**: 10 días laborables seguidos en el repo de GitRaptor, con al menos 3 sesiones de Claude Code en paralelo y el daemon encendido. Los tests siguen en repos temporales (NFR-01); el dogfooding es uso real, no un test.
2. **Detección**: SPIKE-GRP-001 cerrado con su Research Brief: al menos el 90 % de las sesiones detectadas y 0 trabajo humano atribuido a Claude Code.
3. **Cero pérdida de datos**: el gate "repo intacto" (INF-GRP-001) está en verde y se recuperó con `raptor undo` al menos una operación destructiva real de un agente (por ejemplo, un `reset --hard` con trabajo sin commitear).
4. **Protección**: un force-push de un agente a un repo protegido queda bloqueado (US-GRD-001).
5. **Recursos**: los gates RES-01 y RES-02 de INF-GRP-002 están en verde en CI, y `raptor status --resources` (US-GRP-017) muestra a diario la CPU en reposo y la memoria del daemon dentro de su objetivo (CPU < 1 % y RSS < 150 MB con 10 worktrees). ⚠️ **ASSUMPTION**: Rene confirma esas cifras antes de cerrar M1; la cifra exacta del gate la fija la Dev Spec de INF-GRP-002.
6. **Frescura**: la TUI refleja un cambio en menos de 500 ms p95 (NFR-04, gate de INF-CKP-001 e INF-GRP-002).

### Estado del criterio de salida (2026-10-08)

Todo lo que el criterio de salida necesita construir está en `main`. Lo que falta es, sobre todo, evidencia de uso real. Evaluación del orquestador (2026-10-08), validada por el PO.

| # | Criterio | Estado | Evidencia y PR | Qué falta |
|---|---|---|---|---|
| 1 | Uso real | En curso | Primer dogfooding el 2026-10-06 (#126). Instrumento: registro diario de dogfooding, PR #188 ([`tools/dogfooding/`](../../tools/dogfooding/README.md)): una muestra cada 15 minutos con `launchd`, informe del día con el semáforo de los criterios 1, 2 y 5, y la racha | Que Rene lo instale (`tools/dogfooding/install.sh`) y 10 días laborables seguidos con al menos 3 sesiones. El registro es también la evidencia de los criterios 2 (con las marcas de falsos positivos de Rene), 3 (nota de la recuperación real) y 5 (lectura diaria) |
| 2 | Detección | No cumplido | SPIKE-GRP-001 en parte: S1 y S3 (#80) y S4 (#155, #169) con suites guionizadas en macOS; ámbito del `git` ajeno en S3 (#228, TS-GRP-008: de 2/40 a 80/120 commits atribuidos en la medición sintética con Git ajeno en otro worktree) | Medición en el dogfooding real (2 semanas, al menos 50 sesiones) y su Research Brief |
| 3 | Cero pérdida de datos | En parte | Gate "repo intacto" en verde y obligatorio en CI en los tres SO (#30, #34, #97, #109, #113, #163); `raptor undo` deshace operaciones de GitRaptor y Git crudo (US-TMC-002 #90, US-TMC-004 #120) | Recuperar con `raptor undo` una operación destructiva **real** de un agente y anotarla en el registro de dogfooding |
| 4 | Protección | Cumplido (capacidad) | US-GRD-001 (#116, #121): `e2_a_force_push_is_denied_by_the_safe_minimum` ejecuta Git directo con los hooks activos, como lo haría un agente; el mínimo seguro deniega el force-push a cualquier solicitante, agente incluido. Verificado con Git 2.38.5, 2.50 y 2.56 | Nada. El criterio no exige verlo en uso real |
| 5 | Recursos | En parte | Banco de INF-GRP-002 con RES-01 y RES-02 en CI (#76, calibrado en #98): corre en cada PR (ubuntu), en cada push a `main` y cada noche (ubuntu y macOS), sin ser un check obligatorio. `raptor status --resources` (US-GRP-017, #93, #173). CPU en reposo con sesiones: banco `idle` y escaneo S1 sin syscalls por proceso, de 0,38 a 0,08 % con 10 sesiones y 10 worktrees (#192) | La lectura diaria dentro del objetivo durante el dogfooding. ⚠️ **ASSUMPTION** abierta: solo Rene puede confirmar las cifras (CPU < 1 %, RSS < 150 MB con 10 worktrees) |
| 6 | Frescura | Cumplido en macOS | Escenario `tui-modify` del banco con `--gate reference` en el Mac: p95 de punta a punta 125,9 ms (#118); gate de 100 ms de la TUI (#100) y gate E2 con el daemon real (#174). En CI (ubuntu) p95 223,2 ms; allí los 500 ms solo se reportan y bloquea el techo de regresión | Linux y Windows: *Pendiente: etapa de validación multiplataforma* |

**Partes de cada INF que exige M1** (propuesta del PO, aceptada por el orquestador, 2026-10-08): de INF-GRP-001, el gate "repo intacto"; de INF-GRP-002, los gates RES-01 y RES-02 y el de frescura. La auditoría dinámica de `exec` (INF-GRP-001) y RES-03, RES-04, RES-05 y RES-07 (INF-GRP-002) no las pide ningún criterio de salida: pasan a M2, igual que N8 a N11 de TS-GRP-004. Siguen en el MVP.

### Alcance

| Bloque | Item | Prioridad M1 | Estado al 2026-10-08 | Por qué está |
|---|---|---|---|---|
| Ver | US-GRP-001 | Must | Implementada (#46) | Base de todo: repo observado |
| Ver | US-GRP-002 | Must | Implementada (#57, #75) | Cambios y eventos en vivo |
| Ver | US-GRP-007 | Must | Implementada (#80, #119, #124, #155, #169) | Sesiones de Claude Code, el único agente del MVP |
| Ver | US-GRP-008 | Must | Implementada (#315, #322) | El trabajo del desarrollador en su editor nunca se atribuye a Claude Code |
| Ver | US-GRP-009 | Must | Implementada (#106) | La pide US-GRP-004 (registros que sobreviven al reinicio) |
| Ver | US-GRP-004 | Must | Implementada (#112) | Observación continua; la pide la captura continua (US-TMC-004) |
| Ver | TS-GRP-004: N1 a N7 de ADR-CKP-003 § 4 | Must | Implementados (#87). La TS queda en parte por N8 a N11 | Lo que necesita INF-CKP-001; N8 a N11 son Should |
| Ver | INF-CKP-001 | Must | Implementada (#100, #139, #174) | Esqueleto de la TUI y gate de 100 ms |
| Ver | US-CKP-001 | Must | Implementada (#118; ajustes en #126, #130, #131, #136) | La flota en vivo en la TUI |
| Ver | US-WTL-005 | Must | Implementada (#383, sin certificar; falta T012 manual, Linux/Windows) | Origen de cada worktree (Orca, worktrunk, Codex, Claude Code) y marca «ajeno, no tocar»; capacidad `observation.worktree-origin` |
| Ver | US-CKP-022 | Must | Implementada (#366, sin certificar; falta Windows/Linux) | Grafo de carriles: `graph.lanes`, panel y vista `g`; desbloquea US-DSK-005 |
| Ver | US-CKP-012 | Should | Implementada (#360, sin certificar; falta M-01 y Windows/Linux) | Diff de un agente y consultas bajo demanda |
| Ver | SPIKE-GRP-001 | Must | En parte (#80, #155, #169): falta la medición en dogfooding | Se valida durante el dogfooding (criterio 2) |
| Deshacer | TS-TMC-004 | Must | Implementada (#40) | Operación protegida y solicitante |
| Deshacer | US-TMC-001 | Must | Implementada (#61) | Snapshot previo de las operaciones de GitRaptor |
| Deshacer | US-TMC-002 | Must | Implementada (#90) | `raptor undo` |
| Deshacer | US-TMC-004 | Must | Implementada (#120) | **Añadida por el PO**: Claude Code usa Git crudo y `operation.run` aún no existe; sin captura continua el undo no protege nada en el dogfooding |
| Deshacer | US-TMC-006 | Must | Implementada (#198) | `raptor timeline`: qué cambió, cuándo y quién |
| Proteger | US-GRP-012 | Must | Implementada (#55) | Dependencia de US-GRD-001 (rama base `main`) |
| Proteger | INF-GRD-001 | Must | Implementada (#65, #121) | Arnés de la capa de hooks |
| Proteger | US-GRD-001 | Must | Implementada (#116, #121) | Force-push de un agente bloqueado |
| Gates | INF-GRP-001 | Must | En parte; la parte de M1 (gate "repo intacto") está hecha (#30 y siguientes) | Repo intacto: se usa sobre un repo real y propio |
| Gates | INF-GRP-002 | Must | En parte; la parte de M1 (RES-01, RES-02 y frescura) está hecha (#76, #98, #133) | Frescura y huella (RES-01, RES-02) como gate |
| Recursos | US-GRP-017 | Must | Implementada (#93, #173) | Mide el criterio 5 cada día |
| Recursos | TS-GRP-005 | Should | En parte: PR-A en PR #298 y PR-B en PR #323; faltan TD-TMC-002 (hashing de la captura, RES-06) y la cifra de RES-07 en una máquina tranquila | Prioridad de segundo plano del SO (RES-06, RES-07) |
| Deshacer | US-TMC-005 | Should | Implementada (PR #248) | Previo por los hooks que M1 ya instala; poco coste extra. Deuda: TD-TMC-001 |
| MCP mínimo | US-MCP-001, US-MCP-002, US-MCP-003 | Should | Implementadas (#70, #140, #159) | No bloquea la salida: la detección funciona por observación y US-MCP-002 arrastra US-GRP-006 y US-GRD-004. Si no entra, es lo primero de M2 |
| Ver | TS-GRP-004: N8 a N11 | Should | Pendiente; pasan a M2 | Solo si una historia de M1 los usa |
| Usar | US-TMC-023, US-GRP-023, US-GRD-020 | Should | Implementadas (PR #265) | Hallazgos del dogfooding de Rene (2026-10-17): timeline legible con id corto para `raptor restore`, `raptor status` con los archivos sin rastrear resumidos, y `raptor guard status` y la denegación sin servicio de US-GRD-017 con texto claro. Decisión del orquestador (2026-10-17), validada por PO |

**Fuera de M1** (siguen en el MVP): US-TMC-022 (tope de disco; sube a M1 si US-GRP-017 mide un almacén de más de 2 GiB), US-GRP-018 (`raptor doctor`), US-GRP-019 (ahorro de energía; el predictor no está en M1), US-GRP-014, US-GRP-015 e INF-GRP-004 (Rene ya tiene Git y compila desde el código), el predictor de conflictos (SPIKE-CKP-001, TS-CKP-001) y la política de autoría de los commits (US-GRD-018 y US-GRD-019, BR-26): el criterio de salida no la necesita y Claude Code ya añade el trailer `Co-Authored-By` por defecto (decisión del orquestador, 2026-10-06, validada por el PO). Tampoco entran los repos descubiertos (US-GRP-020 y US-GRP-022, Should), `raptor clone` (US-GRP-021, Could) ni la TUI en un repo no observado (US-CKP-025, Should): Rene ya observa sus repos con `raptor repo add` (decisión del orquestador, 2026-10-07, validada por el PO). US-CKP-025 corrige el hallazgo 1 del dogfooding y conviene tomarla en cuanto haya un agente libre. **Al 2026-10-08 ya están en `main`**, sin cambiar el alcance de M1: US-GRD-019, US-GRP-020, US-GRP-022, US-CKP-026 y US-MCP-005 implementadas, y US-GRD-005, US-GRD-018 y US-CKP-025 en parte.

### DAG del hito

Las aristas son "requiere terminada". En verde, lo implementado; en azul, lo implementado en parte (la parte que exige M1 está hecha, salvo SPIKE-GRP-001); en gris, los Should, que no bloquean la salida. Estado al 2026-10-08.

```mermaid
flowchart LR
  classDef done fill:#d1fae5,stroke:#047857,color:#064e3b
  classDef should fill:#f3f4f6,stroke:#9ca3af,color:#374151,stroke-dasharray: 4 3
  classDef exit fill:#fef3c7,stroke:#b45309,color:#78350f
  classDef partial fill:#e0f2fe,stroke:#0369a1,color:#0c4a6e

  G1["US-GRP-001<br/>estado de worktrees"]:::done
  G2["US-GRP-002<br/>eventos en vivo"]:::done
  G7["US-GRP-007<br/>sesiones Claude Code"]:::done
  G9["US-GRP-009<br/>registro explícito"]:::done
  G4["US-GRP-004<br/>observación continua"]:::done
  G12["US-GRP-012<br/>rama base main"]:::done
  G17["US-GRP-017<br/>status --resources"]:::done
  CH["TS-GRP-004<br/>canal N1 a N7"]:::partial
  IG1["INF-GRP-001<br/>repo intacto"]:::partial
  IG2["INF-GRP-002<br/>frescura y huella"]:::partial
  IC1["INF-CKP-001<br/>esqueleto TUI"]:::done
  C1["US-CKP-001<br/>flota en vivo"]:::done
  T4["TS-TMC-004<br/>operación protegida"]:::done
  M1T["US-TMC-001<br/>snapshot previo"]:::done
  M2T["US-TMC-002<br/>undo"]:::done
  M4T["US-TMC-004<br/>captura continua"]:::done
  ID1["INF-GRD-001<br/>arnés de hooks"]:::done
  D1["US-GRD-001<br/>force-push bloqueado"]:::done
  SP["SPIKE-GRP-001<br/>precisión de detección"]:::partial
  TS5["TS-GRP-005<br/>prioridad del SO"]:::should
  M5T["US-TMC-005<br/>previo por hooks"]:::should
  MCP["US-MCP-001 a 003<br/>MCP mínimo"]:::done
  EXIT(["Salida de M1<br/>10 días de dogfooding"]):::exit

  G1 --> G2 --> G7 --> G9 --> G4
  G1 --> G12 --> D1
  G2 --> IG2
  G1 --> G17
  G2 --> G17
  CH --> IC1
  IG2 --> IC1 --> C1
  T4 --> M1T
  G1 --> M1T --> M2T
  M1T --> M4T
  G4 --> M4T
  IG1 --> ID1 --> D1
  IG2 --> TS5
  M4T --> M5T
  D1 --> M5T
  G7 --> MCP
  T4 --> MCP
  C1 --> EXIT
  M2T --> EXIT
  M4T --> EXIT
  D1 --> EXIT
  G17 --> EXIT
  IG1 --> EXIT
  SP --> EXIT
```

**Ruta crítica** (2026-10-05; al 2026-10-08 toda la ruta está implementada y queda el dogfooding): US-GRP-001 → 002 → 007 → 009 → 004 → US-TMC-004 → salida. En paralelo desde hoy: TS-TMC-004 → US-TMC-001 → 002; INF-GRP-001 → INF-GRD-001 → US-GRD-001; INF-GRP-002 y los N1 a N7 del canal → INF-CKP-001 → US-CKP-001.

### Riesgos

1. **¿Alcanza `raptor undo` lo que capturó US-TMC-004?** Si la pila de undo de US-TMC-002 no llega a las operaciones de Git crudo capturadas, el criterio 3 necesita US-TMC-009 (restaurar un punto), que arrastra el timeline (US-TMC-006). Lo confirma la Dev Spec de US-TMC-002 antes de empezarla. Si no llega, US-TMC-009 entra en M1. **Resuelto (2026-10-08)**: US-TMC-004 (#120) mete el Git crudo en la pila de undo, así que no hace falta US-TMC-009 (#90).
2. **N1 a N11 del canal tienen un dueño externo** (TS-GRP-004) y pueden retrasar US-CKP-001. **Resuelto (2026-10-08)**: N1 a N7 entraron con #87 y US-CKP-001 con #118.
3. **Sin canal de instalación**, el binario compilado puede desfasarse del daemon en marcha; ADR-GRP-005 § 4 ("versión incompatible") lo detecta.
4. **US-GRD-001 tiene el merge bloqueado** por SPIKE-GRD-001 en Linux y Windows. Para M1 se acepta en macOS. *Pendiente: etapa de validación multiplataforma*. **Estado (2026-10-08)**: US-GRD-001 se mergeó (#116) y #121 midió las tablas con Git 2.56; la matriz de Linux y Windows sigue pendiente.
5. **Cifras de huella sin decidir**: RES-01 y RES-02 son ⚠️ **ASSUMPTION** hasta que Rene las confirme (criterio 5). Sigue abierto al 2026-10-08.

### Decisiones registradas

| Decisión | Quién |
|---|---|
| Objetivo, criterio de salida y alcance de M1 | Decisión del orquestador (2026-10-05), validada por el PO |
| Añadir US-GRP-001, US-GRP-009, US-GRP-004, US-GRP-012, US-TMC-004, INF-GRP-001 e INF-GRP-002 a la propuesta inicial | Propuesta del PO, aceptada por el orquestador |
| De los cambios del canal, solo N1 a N7 son Must | Propuesta del PO, aceptada por el orquestador |
| **MCP mínimo como Should, no como Must ni fuera de M1** | El PO propuso sacarlo de M1. El orquestador lo deja como Should porque US-MCP-001 ya está en curso, pero no bloquea la salida |
| US-GRP-017 Must; TS-GRP-005 Should; US-TMC-022, US-GRP-018 y US-GRP-019 fuera de M1 | Decisión del orquestador (2026-10-05), validada por el PO y el Arquitecto |
| Repos descubiertos y observación por niveles (propuestas A1 a A4 y B de Rene Bonilla, 2026-10-06): US-GRP-020 y US-GRP-022 Should, US-GRP-021 Could y US-CKP-025 Should, todas en el MVP y fuera de M1; nueva BR-AUTH-003 y enmienda de BR-AUTH-001; la notificación nativa del SO queda fuera del MVP (**Decisión de Rene (2026-10-07)**: ratificado; en el MVP el aviso solo sale en la TUI); A4 pasa a la épica E-002 (Fase 2); la observación por niveles no tiene historia propia y se ve en la enmienda de US-GRP-017 | Decisión del orquestador (2026-10-07), validada por el PO. El PO separó US-GRP-022 de US-GRP-020 (seis escenarios como máximo) |
| Estado de M1 al 2026-10-08: "En curso — en validación (dogfooding)"; criterios 4 y 6 cumplidos, 3 y 5 en parte, 1 en curso y 2 sin cumplir; hace falta un registro diario de dogfooding como evidencia de los criterios 1, 2, 3 y 5 | Evaluación del orquestador (2026-10-08), validada por el PO. El PO pidió no llamarlo "construcción completa" mientras INF-GRP-001 e INF-GRP-002 estén en parte |
| La auditoría dinámica de `exec` (INF-GRP-001), RES-03, RES-04, RES-05 y RES-07 (INF-GRP-002) y N8 a N11 de TS-GRP-004 pasan a M2; siguen en el MVP | Propuesta del PO (2026-10-08), aceptada por el orquestador: ningún criterio de salida los exige |

## Hito EA — Acceso anticipado (alpha semanal)

**Status**: Propuesto (2026-10-28), con el pipeline y la guía en el PR `chore/weekly-alpha` | **Valor**: High
> Plan, criterio de cada alpha y procedimiento del viernes: [release-plan.md § EA](release-plan.md#ea-acceso-anticipado-alpha-semanal). Decisión de Rene (2026-10-28).

**Objetivo.** Un grupo pequeño usa GitRaptor en su Mac con un tag `v0.1.0-alpha.N` cada viernes desde `main` (la primera, el 2026-11-06), solo macOS y sin firmar. Corre en paralelo a M2 y no bloquea su cierre.

**Criterio de cada alpha.**

1. CI en verde en el commit que se etiqueta.
2. Pruebas de humo del orquestador con el binario instalado por `install.sh` (instalar, `raptor repo add`, `raptor guard install`, TUI, `raptor mcp`, `raptor undo` y `restore`, desinstalar).
3. Ninguna regresión de NFR-01 abierta de severidad alta en macOS.
4. Notas de la versión en es y en, con [`docs/releases/alpha-template.md`](../releases/alpha-template.md).

**Alcance.** Sin fichas nuevas: el pipeline extiende INF-GRP-003 e INF-GRP-004 (que siguen en M4 para la release firmada) y se documenta en la enmienda del 2026-10-28 de ADR-GRP-014. La experiencia mínima está en [`docs/guia/primeros-pasos.md`](../guia/primeros-pasos.md) y su [versión en inglés](../guia/primeros-pasos.en.md).

**Recorte de Shoulds de M2 (aplicado el 2026-11-08, decisión de Rene).** Rene aceptó la tanda 1 de [context.md de la app § 10](features/desktop/context.md) (la tanda 2 no se aplica). Salen de M2: la cola de confirmación (US-GRD-015, US-CKP-023, US-MCP-014) a después de v0.1.0 (Fase 2); US-GRD-013, US-TMC-022 y US-GRP-016 a M3; US-CKP-011, US-TMC-008, US-GRP-006 y US-GRP-013 a v0.1.0 (M4). US-TMC-010 no se mueve: está implementada (#319). M2 pasa de 112 a 102 fichas y su criterio de salida 1 dice "o Rene lo sacó **de M2**". Detalle, dudas abiertas y estado comprobado en `main`: [release-plan.md](release-plan.md#recorte-de-shoulds-de-m2-aplicado).

### Decisiones registradas

| Decisión | Quién |
|---|---|
| Alpha semanal cada viernes desde 2026-11-06, solo macOS sin firmar, con notas en es y en | Rene Bonilla (2026-10-28) |
| Versionado del alpha por PR `chore(release)` con `bump-version.sh`; el tag va sobre el commit mergeado; `main` lleva la versión del último alpha | Decisión del orquestador (2026-10-28), validada por el Arquitecto |
| Canal primario: `install.sh` con versión fija; la fórmula de Homebrew queda para cuando exista el tap | Decisión del orquestador (2026-10-28), validada por el Arquitecto |
| Hito EA sin fichas, en paralelo a M2; recorte propuesto de tandas A y B, no aplicado | Propuesta del PO, validada por el Scrum Master (2026-10-28); pendiente de Rene |

---

## Epic: E-002 - Fase 2: Revisión e integración con la plataforma de código
**Status**: Propuesta (2026-10-07) | **Value**: Medium
> Fuente: BRD § 6.2 (Fase 2). No se construye en el MVP. Sin features ni historias expandidas todavía.

*   **Conectar GitHub o Azure DevOps** (propuesta A4 de Rene Bonilla, 2026-10-06; Q48 del contexto del Motor local): el desarrollador conecta su cuenta de GitHub o de Azure DevOps para listar sus repos remotos, clonar uno y observarlo en un paso, y enlazar las ramas de los agentes con sus PRs. Encaja con BR-19 (creación de PRs con work items).
    -   **Condición**: **opt-in explícito**. Sin conectar nada, GitRaptor no usa la red ni guarda tokens (NFR-03, 100 % local). Conectar una cuenta es una decisión del humano, nunca de un agente; observar un repo clonado así sigue exigiendo su confirmación (BR-AUTH-003).
    -   **Status**: Propuesta (pendiente de la edición que le corresponde, pregunta abierta 5 del BRD)
