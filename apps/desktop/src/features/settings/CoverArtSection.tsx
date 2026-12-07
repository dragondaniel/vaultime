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

/**
 * Looks for covers on the web, only for games that have none and only when the
 * player asks. Every cover is shown with what it was matched to, and is saved
 * only when the player accepts it.
 */
export function CoverArtSection({ onError }: { onError: (message: string | null) => void }) {
  const { refresh } = useLibrary();
  const [hasKey, setHasKey] = useState(false);
  const [key, setKey] = useState("");
  const [saving, setSaving] = useState(false);
  const [finding, setFinding] = useState(false);
  const [working, setWorking] = useState(false);
  const [search, setSearch] = useState<api.CoverSearch | null>(null);
  const [summary, setSummary] = useState<string | null>(null);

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

  async function find(retryMissed: boolean) {
    setFinding(true);
    setSearch(null);
    setSummary(null);
    try {
      const found = await api.findOnlineCovers(retryMissed);
      const count = found.proposals.length;
      const parts = [count === 0 ? "No new covers found." : `Found covers for ${count} ${count === 1 ? "game" : "games"}. Pick one for each below, or skip it.`];
      if (found.notFound > 0) {
        parts.push(`${found.notFound} with no match ${found.notFound === 1 ? "is" : "are"} skipped next time.`);
      }
      if (found.waiting > 0) {
        parts.push(`${found.waiting} more wait, so search again afterwards.`);
      }
      setSummary(parts.join(" "));
      setSearch(found);
    } catch (error) {
      onError(describeError(error));
    } finally {
      setFinding(false);
    }
  }

  function drop(gameId: string) {
    setSearch((current) =>
      current === null ? null : { ...current, proposals: current.proposals.filter((proposal) => proposal.gameId !== gameId) },
    );
  }

  async function accept(proposal: api.CoverProposal, option: api.CoverOption) {
    setWorking(true);
    try {
      await api.applyOnlineCover(proposal.gameId, option.imageUrl);
      drop(proposal.gameId);
    } catch (error) {
      onError(describeError(error));
    } finally {
      await refresh();
      setWorking(false);
    }
  }

  async function reject(proposal: api.CoverProposal) {
    setWorking(true);
    try {
      await api.skipOnlineCover(proposal.gameId);
      drop(proposal.gameId);
    } catch (error) {
      onError(describeError(error));
    } finally {
      setWorking(false);
    }
  }

  const proposals = search?.proposals ?? [];

  return (
    <PageSection
      title="Cover art"
      description="Look for covers on the web, but only for games that have none. You pick which cover each game gets, and nothing is saved until you do."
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
        hint={summary ?? "Searches only games with no image and offers up to five covers for each. Sends each title, or its Steam id, to Steam or SteamGridDB. Nothing is saved yet."}
      >
        <Button variant="outline" size="sm" disabled={finding || working} onClick={() => void find(false)}>
          <ImageDown className="size-3.5" />
          {finding ? "Searching…" : "Find missing covers"}
        </Button>
      </PageRow>
      {proposals.map((proposal) => (
        <PageRow key={proposal.gameId} label={proposal.gameTitle} hint="Pick the cover you want, or skip this game.">
          <div className="flex flex-wrap items-start justify-end gap-3">
            {proposal.options.map((option) => (
              <button
                key={option.imageUrl}
                type="button"
                disabled={working}
                title={`Use this cover. Matched "${option.matchedName}" on ${option.source}.`}
                onClick={() => void accept(proposal, option)}
                className="group flex w-20 flex-col items-center gap-1 text-center disabled:opacity-50"
              >
                <img
                  src={option.preview}
                  alt={`Cover for ${proposal.gameTitle}, matched ${option.matchedName} on ${option.source}`}
                  className="h-28 w-20 rounded-md object-cover ring-1 ring-border group-hover:ring-2 group-hover:ring-ring"
                />
                <span className="line-clamp-2 text-xs text-muted-foreground">{option.matchedName}</span>
              </button>
            ))}
            <Button variant="outline" size="sm" disabled={working} onClick={() => void reject(proposal)}>
              Skip
            </Button>
          </div>
        </PageRow>
      ))}
      <PageRow
        label="Games with no match"
        hint="These are skipped on later searches, so each one stays short. Retry them after adding a key or when SteamGridDB has gained covers."
      >
        <Button variant="outline" size="sm" disabled={finding || working} onClick={() => void find(true)}>
          Retry them
        </Button>
      </PageRow>
    </PageSection>
  );
}
