// SPDX-FileCopyrightText: 2026 Vaultime contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useState } from "react";
import { ImageDown } from "lucide-react";
import { PageRow, PageSection } from "@/components/layout/Page";
import { Button } from "@/components/ui/button";
import { PasswordInput } from "@/components/ui/password-input";
import { useLibrary } from "@/features/library/library-context";
import * as api from "@/lib/tauri";
import { describeError } from "@/lib/utils";

/** Fetches covers from the web, only for games that have none, and only when the player asks. */
export function CoverArtSection({ onError }: { onError: (message: string | null) => void }) {
  const { refresh } = useLibrary();
  const [hasKey, setHasKey] = useState(false);
  const [key, setKey] = useState("");
  const [saving, setSaving] = useState(false);
  const [fetching, setFetching] = useState(false);
  const [result, setResult] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    api
      .hasSteamgriddbKey()
      .then((saved) => {
        if (!cancelled) setHasKey(saved);
      })
      .catch((error) => onError(describeError(error)));
    return () => {
      cancelled = true;
    };
  }, [onError]);

  async function saveKey() {
    setSaving(true);
    try {
      await api.setSteamgriddbKey(key);
      setHasKey(key.trim() !== "");
      setKey("");
    } catch (error) {
      onError(describeError(error));
    } finally {
      setSaving(false);
    }
  }

  async function fetchCovers(retryMissed: boolean) {
    setFetching(true);
    setResult(null);
    try {
      const [added, notFound, waiting] = await api.fetchMissingCovers(retryMissed);
      await refresh();
      const found = added === 0 ? "No new covers found." : `Added ${added} ${added === 1 ? "cover" : "covers"}.`;
      const skipped = notFound === 0 ? "" : ` ${notFound} with no match ${notFound === 1 ? "is" : "are"} skipped next time.`;
      const more = waiting === 0 ? "" : ` ${waiting} more ${waiting === 1 ? "waits" : "wait"}, so press the button again.`;
      setResult(found + skipped + more);
    } catch (error) {
      onError(describeError(error));
    } finally {
      setFetching(false);
    }
  }

  return (
    <PageSection
      title="Cover art"
      description="Fetch a cover from the web, but only for games that have none. Nothing is sent until you press the button."
    >
      <PageRow
        label="SteamGridDB key"
        htmlFor="steamgriddb-key"
        field
        hint={
          hasKey
            ? "A key is saved. Paste a new one to replace it, or save an empty field to remove it."
            : "Free from your preferences page on steamgriddb.com. Steam games work without one."
        }
      >
        <div className="flex items-center gap-2">
          <PasswordInput
            id="steamgriddb-key"
            value={key}
            autoComplete="off"
            placeholder={hasKey ? "Saved" : "API key"}
            onChange={(event) => setKey(event.target.value)}
          />
          <Button variant="outline" size="sm" disabled={saving || (!hasKey && key.trim() === "")} onClick={() => void saveKey()}>
            Save
          </Button>
        </div>
      </PageRow>
      <PageRow
        label="Missing covers"
        hint={result ?? "Searches only games with no image. Sends each title, or its Steam id, to Steam or SteamGridDB."}
      >
        <Button variant="outline" size="sm" disabled={fetching} onClick={() => void fetchCovers(false)}>
          <ImageDown className="size-3.5" />
          {fetching ? "Fetching…" : "Fetch missing covers"}
        </Button>
      </PageRow>
      <PageRow label="Games with no match" hint="These are skipped on later runs, so each run stays small. Retry them after adding a key or when SteamGridDB has gained covers.">
        <Button variant="outline" size="sm" disabled={fetching} onClick={() => void fetchCovers(true)}>
          Retry them
        </Button>
      </PageRow>
    </PageSection>
  );
}
