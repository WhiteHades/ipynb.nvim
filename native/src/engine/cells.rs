use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::time::Instant;

use super::{Engine, point};

#[derive(Clone)]
pub(super) struct Cell {
    pub(super) id: u64,
    pub(super) buf: u64,
    pub(super) kernel: String,
    pub(super) begin: [usize; 2],
    pub(super) end: [usize; 2],
    pub(super) source: String,
    pub(super) notebook_id: Option<String>,
    pub(super) outputs: Vec<Value>,
    pub(super) html_revision: u64,
    pub(super) count: Value,
    pub(super) status: &'static str,
    pub(super) success: bool,
    pub(super) old: bool,
    // The editor reports the cell text as deleted; undo can bring it back.
    pub(super) deleted: bool,
    pub(super) clear_next: bool,
    pub(super) started: Option<Instant>,
    pub(super) elapsed: f64,
}

impl Cell {
    pub(super) fn html(&self) -> Option<&Value> {
        self.outputs
            .iter()
            .rev()
            .find_map(|output| output["data"].get("text/html"))
    }
}

impl Engine {
    pub(super) fn sync_positions(&mut self, params: &Value) {
        if let Some(positions) = params["positions"].as_array().filter(|p| !p.is_empty()) {
            let mut cells: std::collections::HashMap<_, _> =
                self.cells.iter_mut().map(|cell| (cell.id, cell)).collect();
            for pos in positions {
                let Some(id) = pos["id"].as_u64() else {
                    continue;
                };
                let Some(cell) = cells.get_mut(&id) else {
                    continue;
                };
                let deleted = pos["deleted"] == true;
                if cell.deleted != deleted {
                    cell.deleted = deleted;
                    self.rendered.remove(&cell.id);
                    self.dirty.insert(cell.buf);
                }
                if !cell.deleted {
                    let begin = point(&pos["begin"]);
                    let end = point(&pos["end"]);
                    if cell.begin != begin || cell.end != end {
                        self.rendered.remove(&cell.id);
                        cell.begin = begin;
                        cell.end = end;
                    }
                    if let Some(source) = pos["source"]
                        .as_str()
                        .filter(|source| *source != cell.source)
                    {
                        self.rendered.remove(&cell.id);
                        source.clone_into(&mut cell.source);
                    }
                }
            }
        }
    }

    pub(super) fn new_cell(
        &mut self,
        buf: u64,
        kernel: String,
        begin: [usize; 2],
        end: [usize; 2],
        source: String,
    ) -> Result<u64> {
        let exact = |c: &Cell| c.buf == buf && c.begin == begin && c.end == end;
        let replaces = |c: &Cell| exact(c) || c.buf == buf && c.begin < end && begin < c.end;
        if self
            .cells
            .iter()
            .any(|c| c.status == "running" && replaces(c))
        {
            bail!("Cannot replace a running cell; interrupt it first");
        }
        let previous = self
            .cells
            .iter()
            .find(|c| exact(c))
            .map(|c| (c.id, c.notebook_id.clone()));
        self.cells.retain(|c| !replaces(c));
        self.prune_requests();
        Ok(self
            .append_cell(buf, kernel, begin, end, source, previous)
            .id)
    }

    pub(super) fn append_cell(
        &mut self,
        buf: u64,
        kernel: String,
        begin: [usize; 2],
        end: [usize; 2],
        source: String,
        previous: Option<(u64, Option<String>)>,
    ) -> &mut Cell {
        let (id, notebook_id) = if let Some((id, notebook_id)) = previous {
            self.html_assets.remove(&id);
            self.rendered.remove(&id);
            (id, notebook_id)
        } else {
            let id = self.next_cell;
            self.next_cell += 1;
            (id, None)
        };
        self.cells.push(Cell {
            id,
            buf,
            kernel,
            begin,
            end,
            source,
            notebook_id,
            outputs: vec![],
            html_revision: 0,
            count: Value::Null,
            status: "new",
            success: true,
            old: false,
            deleted: false,
            clear_next: false,
            started: None,
            elapsed: 0.0,
        });
        self.dirty.insert(buf);
        self.cells.last_mut().unwrap()
    }

    pub(super) fn prune_requests(&mut self) {
        let live: std::collections::HashSet<u64> = self.cells.iter().map(|c| c.id).collect();
        self.requests.retain(|_, id| live.contains(id));
        self.rendered.retain(|id| live.contains(id));
        self.html_assets.retain(|id, _| live.contains(id));
        self.deleted_metadata.retain(|id, _| live.contains(id));
    }

    pub(super) fn execute_cell(&mut self, id: u64) -> Result<()> {
        let cell = self
            .cells
            .iter_mut()
            .find(|c| c.id == id)
            .context("Cell no longer exists")?;
        if cell.deleted {
            bail!("Cell was deleted");
        }
        if cell.status == "running" {
            bail!("Cell is already running");
        }
        let kernel = self
            .kernels
            .get_mut(&cell.kernel)
            .context("Kernel is unavailable")?;
        let request = kernel.execute(&cell.source)?;
        self.rendered.remove(&id);
        self.html_assets.remove(&id);
        cell.outputs.clear();
        cell.count = Value::Null;
        cell.status = "hold";
        cell.success = true;
        cell.old = false;
        cell.clear_next = false;
        cell.elapsed = 0.0;
        cell.started = None;
        self.requests.retain(|_, cell_id| *cell_id != id);
        self.requests.insert(request, id);
        self.dirty.insert(cell.buf);
        Ok(())
    }
}
