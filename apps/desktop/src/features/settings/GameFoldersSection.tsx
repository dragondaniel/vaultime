// SPDX-FileCopyrightText: 2026 Vaultime contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useState } from "react";
import { FolderPlus, Search, Undo2, X } from "lucide-react";
import { PageRow, PageSection } from "@/components/layout/Page";
import { Button } from "@/components/ui/button";
import { DiscoverGamesDialog } from "@/features/library/components/DiscoverGamesDialog";
import { useLibrary } from "@/features/library/library-context";
import { openFileDialog } from "@/lib/platform";
import * as api from "@/lib/tauri";
import { describeError } from "@/lib/utils";

/**
 * The folders Discover and the look at running programs search for games. The
 * usual game folders of the drives start in the list, and any can be removed.
 */
export function GameFoldersSection({ onError }: { onError: (message: string | null) => void }) {
  const { refresh } = useLibrary();
  const [folders, setFolders] = useState<string[]>([]);
  const [saving, setSaving] = useState(false);
  // The folder Discover scans on its own, while its dialog is open.
  const [scanning, setScanning] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    api
      .getScanFolders()
      .then((shown) => {
        if (!cancelled) setFolders(shown);
      })
      .catch((error) => onError(describeError(error)));
    return () => {
      cancelled = true;
    };
  }, [onError]);

  async function change(action: () => Promise<string[]>) {
    setSaving(true);
    try {
      setFolders(await action());
    } catch (error) {
      onError(describeError(error));
    } finally {
      setSaving(false);
    }
  }

  async function add() {
    try {
      const selected = await openFileDialog({ multiple: false, directory: true, title: "Choose a game folder" });
      if (typeof selected === "string") await change(() => api.setScanFolders([...folders, selected]));
    } catch (error) {
      onError(describeError(error));
    }
  }

  return (
    <PageSection
      title="Game folders"
      description="Where Vaultime looks for games. It never searches the whole computer, only these folders, a few levels deep. The usual game folders of your drives start in the list, and you can remove any you do not need."
    >
      {folders.map((folder) => (
        <PageRow key={folder} label={<span className="break-all font-mono text-xs">{folder}</span>}>
          <div className="flex items-center gap-2">
            <Button variant="outline" size="sm" disabled={saving} onClick={() => setScanning(folder)}>
              <Search className="size-3.5" />
              Scan
              <span className="sr-only"> {folder}</span>
            </Button>
            <Button
              variant="outline"
              size="sm"
              disabled={saving}
              onClick={() => void change(() => api.setScanFolders(folders.filter((entry) => entry !== folder)))}
            >
              <X className="size-3.5" />
              Remove
              <span className="sr-only"> {folder}</span>
            </Button>
          </div>
        </PageRow>
      ))}
      <PageRow
        label="Add a folder"
        hint={
          folders.length === 0
            ? "No folders are listed, so nothing is searched. Add one, or restore the usual game folders."
            : "Vaultime searches only the folders listed above."
        }
      >
        <Button variant="outline" size="sm" disabled={saving} onClick={() => void add()}>
          <FolderPlus className="size-3.5" />
          Add folder
        </Button>
      </PageRow>
      <PageRow
        label="Usual game folders"
        hint="Starts again from the common library folders of your drives, like Games or Epic Games, where they exist. Folders you added are removed."
      >
        <Button variant="outline" size="sm" disabled={saving} onClick={() => void change(() => api.resetScanFolders())}>
          <Undo2 className="size-3.5" />
          Restore
        </Button>
      </PageRow>
      <DiscoverGamesDialog
        open={scanning !== null}
        onOpenChange={(open) => {
          if (!open) setScanning(null);
        }}
        onImported={() => void refresh()}
        folders={scanning === null ? undefined : [scanning]}
      />
    </PageSection>
  );
}
