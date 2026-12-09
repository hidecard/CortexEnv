// Local analysis workspace (client-side only).
// The v1 API has no workspace/dataset endpoints — workspace bindings are
// explicitly rejected by the server — so a workspace here is a named
// collection of uploaded files plus the current analysis code, held in
// memory for this tab. Files are never persisted to disk by the app.

import type { DatasetFile } from "./files";

export interface Workspace {
  name: string;
  createdAt: string;
  files: DatasetFile[];
  selectedFile: string | null;
}

export function createWorkspace(name: string): Workspace {
  return {
    name: name.trim() || "default",
    createdAt: new Date().toISOString(),
    files: [],
    selectedFile: null,
  };
}

export function addFile(ws: Workspace, file: DatasetFile): Workspace {
  const files = ws.files.filter((f) => f.name !== file.name);
  files.push(file);
  return { ...ws, files, selectedFile: file.name };
}

export function removeFile(ws: Workspace, name: string): Workspace {
  const files = ws.files.filter((f) => f.name !== name);
  return {
    ...ws,
    files,
    selectedFile: ws.selectedFile === name ? (files[0]?.name ?? null) : ws.selectedFile,
  };
}

export function selectedDataset(ws: Workspace): DatasetFile | null {
  return ws.files.find((f) => f.name === ws.selectedFile) ?? ws.files[0] ?? null;
}

export function clearWorkspace(ws: Workspace): Workspace {
  return { ...ws, files: [], selectedFile: null };
}
