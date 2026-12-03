import { useEffect, useRef } from "react";
import { useTranslation } from "react-i18next";
import type { RepoTargetDto } from "@/client/engine-types";
import { Button, CopyCommand, Dialog } from "@/ui";
import { useAddRepo } from "./useAddRepo";

const body = "m-0 text-text-main [font:var(--gr-type-body)]";
const muted = "m-0 text-text-muted [font:var(--gr-type-body)]";

/** The folder the person chose. `name` and `path` come from the backend already sanitized; they only ever render as text. */
function TargetRow({ target }: { target: RepoTargetDto }) {
  return (
    <div className="flex flex-col">
      <span className="text-text-main [font:var(--gr-type-body-strong)]">{target.name}</span>
      <span className="break-all text-text-muted [font:var(--gr-type-mono)]">{target.path}</span>
    </div>
  );
}

/**
 * The add-repo dialog (a1/a2): the chosen folder and, by state, the button that asks for the OS check, the command to
 * run in the person's own terminal, or the reason nothing was added. The webview never sends a path or runs the
 * command: it only starts the pick and asks to add the target the backend holds. Mounted once, by `EngineCenter`.
 */
export function AddRepoFlow() {
  const { t } = useTranslation();
  const flow = useAddRepo();
  const { view } = flow;
  const pickRef = useRef<HTMLButtonElement>(null);
  const needsPick = view.state === "error" && view.pickAgain;
  const errorText = view.state === "error" ? view.text : null;

  // An error that appears in an open dialog takes the focus to the way out; a fresh one gets it from `data-autofocus`.
  useEffect(() => {
    if (needsPick) pickRef.current?.focus();
  }, [needsPick, errorText]);

  if (view.state === "none") return null;

  const pick = (
    <Button
      ref={pickRef}
      data-autofocus=""
      variant="secondary"
      pending={flow.picking}
      onClick={(e) => flow.pickAgain(e.currentTarget)}
      className="self-start"
    >
      {t("onb.pick.again")}
    </Button>
  );

  const name = "target" in view && view.target !== null ? view.target.name : "";
  const description =
    view.state === "copy"
      ? t("onb.factor.unavailable")
      : view.state === "observed"
        ? t("onb.state.observed", { name })
        : view.state === "added"
          ? t("onb.state.added", { name })
          : t("onb.pick.help");

  const common = {
    open: flow.open,
    onOpenChange: (open: boolean) => {
      if (!open) flow.close();
    },
    title: t("onb.pick.title"),
    description,
    returnFocusRef: flow.openerRef,
  };

  if (view.state === "confirm") {
    const { target } = view;
    return (
      <Dialog
        {...common}
        kind="confirm"
        confirm={{ label: t("onb.add.factor"), variant: "secondary", pending: flow.adding, onConfirm: () => flow.add(target.targetId) }}
      >
        <TargetRow target={target} />
        {pick}
      </Dialog>
    );
  }

  const acknowledge = { label: t("onb.close") };
  return (
    <Dialog {...common} kind="info" acknowledge={acknowledge}>
      {view.state === "copy" ? (
        <>
          <TargetRow target={view.target} />
          {view.command.state === "offered" ? (
            <>
              <CopyCommand command={view.command.command} />
              <p className={muted}>{t("onb.terminal.where")}</p>
              <p role="status" className={muted}>
                {t("onb.cmd.wait")}
              </p>
            </>
          ) : (
            <p className={body}>{t(view.command.text)}</p>
          )}
          {pick}
        </>
      ) : null}
      {view.state === "observed" ? (
        <Button variant="primary" data-autofocus="" onClick={() => flow.openRepo(view.repoId)} className="self-start">
          {t("onb.state.open", { name: view.target.name })}
        </Button>
      ) : null}
      {view.state === "error" ? (
        <>
          <p role="alert" className="m-0 text-danger-text [font:var(--gr-type-body)]">
            {t(view.text)}
          </p>
          {view.pickAgain ? pick : null}
        </>
      ) : null}
    </Dialog>
  );
}
