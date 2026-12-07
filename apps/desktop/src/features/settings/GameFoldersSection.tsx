// SPDX-FileCopyrightText: 2026 Vaultime contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useState } from "react";
import { FolderPlus, Undo2, X } from "lucide-react";
import { PageRow, PageSection } from "@/components/layout/Page";
import { Button } from "@/components/ui/button";
import { openFileDialog } from "@/lib/platform";
import * as api from "@/lib/tauri";
import { describeError } from "@/lib/utils";

/**
 * The folders Discover and the look at running programs search for games. While
 * none are chosen, the default game folders of each drive are searched.
 */
export function GameFoldersSection({ onError }: { onError: (message: string | null) => void }) {
  const [chosen, setChosen] = useState<string[]>([]);
  const [scanned, setScanned] = useState<string[]>([]);
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    let cancelled = false;
    Promise.all([api.getScanFolders(), api.getDefaultScanPaths()])
      .then(([own, now]) => {
        if (cancelled) return;
        setChosen(own);
        setScanned(now);
      })
      .catch((error) => onError(describeError(error)));
    return () => {
      cancelled = true;
    };
  }, [onError]);

  async function save(next: string[]) {
    setSaving(true);
    try {
      const kept = await api.setScanFolders(next);
      setChosen(kept);
      setScanned(await api.getDefaultScanPaths());
    } catch (error) {
      onError(describeError(error));
    } finally {
      setSaving(false);
    }
  }

  async function add() {
    try {
      const selected = await openFileDialog({ multiple: false, directory: true, title: "Choose a game folder" });
      if (typeof selected === "string") await save([...chosen, selected]);
    } catch (error) {
      onError(describeError(error));
    }
  }

  return (
    <PageSection
      title="Game folders"
      description="Where Vaultime looks for games. It never searches the whole computer, only these folders, a few levels deep."
    >
      {chosen.map((folder) => (
        <PageRow key={folder} label={<span className="font-mono text-fine break-all">{folder}</span>}>
          <Button
            variant="outline"
            size="sm"
            disabled={saving}
            onClick={() => void save(chosen.filter((entry) => entry !== folder))}
          >
            <X className="size-3.5" />
            Remove
            <span className="sr-only"> {folder}</span>
          </Button>
        </PageRow>
      ))}
      <PageRow
        label="Add a folder"
        hint={
          chosen.length === 0
            ? scanned.length === 0
              ? "None chosen yet. The usual game folders of your drives, like Games or Epic Games, are searched when they exist, and none were found."
              : `None chosen yet, so the usual game folders are searched: ${scanned.join(", ")}`
            : "Only the folders above are searched. Remove them all to go back to the usual game folders."
        }
      >
        <Button variant="outline" size="sm" disabled={saving} onClick={() => void add()}>
          <FolderPlus className="size-3.5" />
          Add folder
        </Button>
      </PageRow>
      {chosen.length > 0 && (
        <PageRow label="Back to the defaults" hint="Searches the usual game folders of your drives again.">
          <Button variant="outline" size="sm" disabled={saving} onClick={() => void save([])}>
            <Undo2 className="size-3.5" />
            Use defaults
          </Button>
        </PageRow>
      )}
    </PageSection>
  );
}
