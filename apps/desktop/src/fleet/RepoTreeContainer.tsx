import { skipToken, useQuery } from "@tanstack/react-query";
import { useMemo } from "react";
import { useTranslation } from "react-i18next";
import type { RepoFleet } from "@/client/engine-types";
import { engineKeys } from "@/client/queries";
import type { GlobalEntry } from "@/state/engine-cache";
import { useEngineStore } from "@/state/engine-store";
import { canAdd } from "@/onboarding/add-repo-model";
import { useAddRepoStart } from "@/onboarding/useAddRepo";
import { useUiStore } from "@/state/ui-store";
import { Button } from "@/ui";
import { fleetCards } from "./fleet-model";
import { RepoTree } from "./RepoTree";
import { useNow } from "./useNow";

/** The sidebar tree wired to the cache and the store: repos from `global`, the open repo's cards in fleet order. */
export function RepoTreeContainer() {
  const { t } = useTranslation();
  const selected = useUiStore((s) => s.selectedRepoId);
  const selectRepo = useUiStore((s) => s.selectRepo);
  const activity = useEngineStore((s) => s.session?.activity ?? false);
  const global = useQuery<GlobalEntry>({ queryKey: engineKeys.global, queryFn: skipToken }).data;
  const fleet = useQuery<RepoFleet>({ queryKey: engineKeys.repo(selected ?? ""), queryFn: skipToken, enabled: selected !== null }).data;
  const { mode, busyKey, start } = useAddRepoStart();
  const nowMs = useNow();
  const cards = useMemo(() => (fleet === undefined ? [] : fleetCards(fleet, nowMs, activity, t)), [fleet, nowMs, activity, t]);
  return (
    <>
      <RepoTree repos={global?.repos} selectedRepoId={selected} cards={cards} onOpen={selectRepo} />
      {canAdd(mode) ? (
        <div className="p-(--gr-space-2)">
          <Button variant="secondary" size="sm" pending={busyKey === "sidebar"} disabled={busyKey !== null && busyKey !== "sidebar"} onClick={(e) => start("sidebar", e.currentTarget)}>
            {t("onb.sidebar.add")}
          </Button>
        </div>
      ) : null}
    </>
  );
}
