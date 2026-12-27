use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use editor::{
    Anchor, BufferSearchEvent, BufferSearchQuery, Editor, EditorSettings, MultiBufferSnapshot,
    ToOffset as _, display_map::CustomBlockId,
};
use gpui::{
    AnyElement, App, Bounds, Context, Element, ElementId, Entity, GlobalElementId,
    InspectorElementId, LayoutId, Pixels, ScrollHandle, Subscription, Window, point, px, size,
};
use markdown::Markdown;
use settings::Settings as _;

use crate::{LivePreviewAddon, TableCellPosition, cell_math_ranges, wikilink_link_text_with_spans};

/// A 1-to-1 UTF-8 byte mapping between a cell-relative source range and a
/// piece-local Markdown source range (equal byte lengths).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SourceSpan {
    pub cell_range: Range<usize>,
    pub piece_range: Range<usize>,
}

/// Owned cell segment produced alongside its UTF-8 source mapping.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MappedCellSegment {
    Text {
        markdown_source: String,
        spans: Vec<SourceSpan>,
        space_before: bool,
        space_after: bool,
    },
    Math(String),
}

/// Builds the rendered segments for a table cell's raw buffer text while
/// retaining a cell-relative UTF-8 byte map to each text piece's Markdown
/// source. Generated wikilink syntax (`[`, `](<oneide-wikilink://...>)`) is
/// excluded from the map so only original content bytes can highlight.
pub(crate) fn map_cell_segments(raw_cell_text: &str) -> Vec<MappedCellSegment> {
    let trimmed_start = raw_cell_text.len() - raw_cell_text.trim_start().len();
    let trimmed = raw_cell_text.trim();

    let (rewritten, spans) = wikilink_link_text_with_spans(trimmed, trimmed_start);
    let formulas = cell_math_ranges(&rewritten);
    if formulas.is_empty() {
        return vec![MappedCellSegment::Text {
            markdown_source: rewritten,
            spans,
            space_before: false,
            space_after: false,
        }];
    }

    let mut segments = Vec::new();
    let mut cursor = 0;
    for (construct, source) in formulas {
        if let Some(between) = rewritten.get(cursor..construct.start) {
            push_mapped_text_segment(&mut segments, between, cursor, &spans);
        }
        if let Some(formula) = rewritten.get(source) {
            segments.push(MappedCellSegment::Math(formula.to_string()));
        }
        cursor = construct.end;
    }
    if let Some(rest) = rewritten.get(cursor..) {
        push_mapped_text_segment(&mut segments, rest, cursor, &spans);
    }
    segments
}

fn push_mapped_text_segment(
    segments: &mut Vec<MappedCellSegment>,
    between: &str,
    between_start: usize,
    rewritten_spans: &[SourceSpan],
) {
    let trimmed = between.trim();
    if trimmed.is_empty() {
        return;
    }
    let leading = between.len() - between.trim_start().len();
    let slice_start = between_start + leading;
    let slice_end = slice_start + trimmed.len();
    let piece_spans = slice_source_spans(rewritten_spans, slice_start..slice_end);
    segments.push(MappedCellSegment::Text {
        markdown_source: trimmed.to_string(),
        spans: piece_spans,
        space_before: between.starts_with(char::is_whitespace),
        space_after: between.ends_with(char::is_whitespace),
    });
}

fn slice_source_spans(spans: &[SourceSpan], slice: Range<usize>) -> Vec<SourceSpan> {
    let mut out = Vec::new();
    for span in spans {
        let start = span.piece_range.start.max(slice.start);
        let end = span.piece_range.end.min(slice.end);
        if start < end {
            let delta_start = start - span.piece_range.start;
            let delta_end = end - span.piece_range.start;
            out.push(SourceSpan {
                cell_range: (span.cell_range.start + delta_start)
                    ..(span.cell_range.start + delta_end),
                piece_range: (start - slice.start)..(end - slice.start),
            });
        }
    }
    out
}

/// Maps a cell-relative byte range through `spans`, emitting piece-local ranges
/// in reading order.
pub(crate) fn map_cell_range_to_piece(
    cell_rel: Range<usize>,
    spans: &[SourceSpan],
) -> Vec<Range<usize>> {
    if cell_rel.start >= cell_rel.end {
        return Vec::new();
    }
    let mut out = Vec::new();
    for span in spans {
        let start = cell_rel.start.max(span.cell_range.start);
        let end = cell_rel.end.min(span.cell_range.end);
        if start < end {
            let delta_start = start - span.cell_range.start;
            let delta_end = end - span.cell_range.start;
            out.push((span.piece_range.start + delta_start)..(span.piece_range.start + delta_end));
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct OwnedSearchQuery {
    text: String,
    is_regex: bool,
    case_sensitive: bool,
    whole_word: bool,
    search_within_ranges: Vec<Range<Anchor>>,
}

impl OwnedSearchQuery {
    fn from_ref(query: &BufferSearchQuery<'_>) -> Self {
        Self {
            text: query.text.to_string(),
            is_regex: query.is_regex,
            case_sensitive: query.case_sensitive,
            whole_word: query.whole_word,
            search_within_ranges: query.search_within_ranges.to_vec(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HighlightVisibility {
    Pending,
    Visible,
    Hidden,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CellSearchTint {
    None,
    Match,
    ActiveMatch,
}

/// Identity captured when scheduling any deferred layout callback (text or
/// fallback bounds) so stale geometry from an older search generation, edit
/// epoch, or activation is rejected before mutating state or scrolling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LayoutCallbackContext {
    pub generation: u64,
    pub edit_epoch: usize,
    pub block_id: CustomBlockId,
    pub activation_id: Option<u64>,
}

pub(crate) struct MountedTablePiece {
    pub piece_index: usize,
    pub markdown: Entity<Markdown>,
    pub spans: Vec<SourceSpan>,
    pub parse_completed: bool,
    pub highlights: Vec<Range<usize>>,
    /// Maps `global_match_index -> contiguous local highlight index range`.
    pub global_to_local: Vec<(usize, Range<usize>)>,
    pub active_local_span: Option<Range<usize>>,
    pub local_visibility: Vec<HighlightVisibility>,
}

impl MountedTablePiece {
    fn local_span_for_global(&self, global_ix: usize) -> Option<Range<usize>> {
        self.global_to_local
            .iter()
            .find_map(|(ix, range)| (*ix == global_ix).then(|| range.clone()))
    }
}

pub(crate) struct MountedTableCell {
    pub position: TableCellPosition,
    pub range: Range<Anchor>,
    pub pieces: Vec<MountedTablePiece>,
    /// Global match indices intersecting this cell with no mapped text fragments.
    pub unmapped_matches: Vec<usize>,
    /// Global match indices intersecting this cell with at least one mapped text fragment.
    pub mapped_matches: Vec<usize>,
}

impl MountedTableCell {
    pub(crate) fn tint_kind(&self, active_match_index: Option<usize>) -> CellSearchTint {
        let mut tint = CellSearchTint::None;
        for &global_ix in &self.unmapped_matches {
            if active_match_index == Some(global_ix) {
                return CellSearchTint::ActiveMatch;
            }
            tint = CellSearchTint::Match;
        }
        for &global_ix in &self.mapped_matches {
            let mut has_any = false;
            let mut all_hidden = true;
            for piece in &self.pieces {
                if let Some(local_span) = piece.local_span_for_global(global_ix) {
                    for local_ix in local_span {
                        has_any = true;
                        if piece.local_visibility.get(local_ix).copied()
                            != Some(HighlightVisibility::Hidden)
                        {
                            all_hidden = false;
                            break;
                        }
                    }
                }
                if !all_hidden {
                    break;
                }
            }
            if has_any && all_hidden {
                if active_match_index == Some(global_ix) {
                    return CellSearchTint::ActiveMatch;
                }
                tint = CellSearchTint::Match;
            }
        }
        tint
    }
}

pub(crate) struct MountedTable {
    pub table_range: Range<Anchor>,
    pub scroll_handle: ScrollHandle,
    pub cells: Vec<MountedTableCell>,
    cell_indices: HashMap<TableCellPosition, usize>,
    pub line_height: std::cell::Cell<Pixels>,
    pub _parse_subscriptions: Vec<Subscription>,
}

impl MountedTable {
    pub(crate) fn new(
        table_range: Range<Anchor>,
        scroll_handle: ScrollHandle,
        cells: Vec<MountedTableCell>,
        parse_subscriptions: Vec<Subscription>,
    ) -> Self {
        let cell_indices = cells
            .iter()
            .enumerate()
            .map(|(ix, cell)| (cell.position, ix))
            .collect();
        Self {
            table_range,
            scroll_handle,
            cells,
            cell_indices,
            line_height: std::cell::Cell::new(px(20.)),
            _parse_subscriptions: parse_subscriptions,
        }
    }

    fn cell(&self, position: TableCellPosition) -> Option<&MountedTableCell> {
        let &ix = self.cell_indices.get(&position)?;
        self.cells.get(ix)
    }

    fn cell_mut(&mut self, position: TableCellPosition) -> Option<&mut MountedTableCell> {
        let &ix = self.cell_indices.get(&position)?;
        self.cells.get_mut(ix)
    }
}

#[derive(Clone, Debug)]
enum CandidateState {
    Pending,
    Visible(Vec<Bounds<Pixels>>),
    Hidden,
}

#[derive(Clone, Debug)]
enum CandidateTarget {
    /// Local highlight index span inside `Markdown::search_highlights()`.
    HighlightSpan(Range<usize>),
    /// Piece-local UTF-8 byte ranges to measure without painting highlights
    /// (used when activating a match while the Find bar is dismissed).
    Unhighlighted(Vec<Range<usize>>),
}

#[derive(Clone, Debug)]
struct RevealCandidate {
    block_id: CustomBlockId,
    cell_position: TableCellPosition,
    target: CandidateTarget,
    state: CandidateState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FallbackBoundsTarget {
    Cell(TableCellPosition),
    TableBoundary,
}

struct PendingTableReveal {
    generation: u64,
    activation_id: u64,
    global_match_index: usize,
    anchor_range: Range<Anchor>,
    use_mapped_highlights: bool,
    block_ids: Vec<CustomBlockId>,
    /// Block currently being inspected in document order; only this block can
    /// report window-space coordinates for reveal, preventing stale coordinates
    /// from being cached across scrolls.
    active_block_id: CustomBlockId,
    first_table_id: CustomBlockId,
    candidates: Vec<RevealCandidate>,
    /// Maps `(block_id, cell_position, piece_index)` to its index in
    /// `candidates` for O(1) piece lookups and layout-callback updates.
    candidate_index_by_piece: HashMap<(CustomBlockId, TableCellPosition, usize), usize>,
    first_cell: Option<(CustomBlockId, TableCellPosition)>,
    first_cell_bounds: Option<Bounds<Pixels>>,
    table_bounds: Option<Bounds<Pixels>>,
    scrolled_to_block: Option<CustomBlockId>,
}

struct RecentTableReveal {
    generation: u64,
    activation_id: u64,
    edit_epoch: usize,
    global_match_index: usize,
    anchor_range: Range<Anchor>,
    use_mapped_highlights: bool,
    block_id: CustomBlockId,
    block_row: u32,
    scroll_y: f64,
    table_scroll_x: Pixels,
    rearm_count: u8,
}

#[derive(Default)]
pub(crate) struct TableSearchState {
    generation: u64,
    activation_id: u64,
    /// Tracks whether a Find session is active (set on `SearchStarted` and
    /// non-empty `MatchesUpdated`, cleared on `MatchesCleared`), separately
    /// from whether highlights were painted (`!matches.is_empty()`), so
    /// dismissed macOS external-query activations still reveal without
    /// leaving stray highlights.
    search_active: bool,
    last_query: Option<OwnedSearchQuery>,
    matches: Vec<Range<Anchor>>,
    active_match_index: Option<usize>,
    mounted_tables: HashMap<CustomBlockId, MountedTable>,
    pending_reveal: Option<PendingTableReveal>,
    recent_reveal: Option<RecentTableReveal>,
    /// Incremented on buffer edits so unchanged anchor slices still re-resolve
    /// against the updated snapshot and queued layout callbacks are rejected.
    buffer_edit_epoch: u64,
    last_resolved_edit_epoch: Option<u64>,
    #[cfg(test)]
    last_revealed_block_id: Option<CustomBlockId>,
    #[cfg(test)]
    last_revealed_target_bounds: Option<Bounds<Pixels>>,
}

impl TableSearchState {
    pub(crate) fn has_active_search(&self) -> bool {
        !self.matches.is_empty()
    }

    pub(crate) fn has_pending_candidate_in_cell(
        &self,
        block_id: CustomBlockId,
        position: TableCellPosition,
    ) -> bool {
        self.pending_reveal.as_ref().is_some_and(|pending| {
            pending.active_block_id == block_id
                && pending
                    .candidates
                    .iter()
                    .any(|c| c.block_id == block_id && c.cell_position == position)
        })
    }

    pub(crate) fn pending_unhighlighted_ranges(
        &self,
        block_id: CustomBlockId,
        position: TableCellPosition,
        piece_index: usize,
    ) -> Option<Vec<Range<usize>>> {
        let pending = self.pending_reveal.as_ref()?;
        if pending.use_mapped_highlights || pending.active_block_id != block_id {
            return None;
        }
        let &candidate_ix =
            pending
                .candidate_index_by_piece
                .get(&(block_id, position, piece_index))?;
        match &pending.candidates.get(candidate_ix)?.target {
            CandidateTarget::Unhighlighted(ranges) => Some(ranges.clone()),
            CandidateTarget::HighlightSpan(_) => None,
        }
    }

    pub(crate) fn layout_context(
        &self,
        block_id: CustomBlockId,
        edit_epoch: usize,
    ) -> LayoutCallbackContext {
        let activation_id = self
            .pending_reveal
            .as_ref()
            .filter(|pending| pending.active_block_id == block_id)
            .map(|pending| pending.activation_id);
        LayoutCallbackContext {
            generation: self.generation,
            edit_epoch,
            block_id,
            activation_id,
        }
    }

    pub(crate) fn scroll_handle(&self, block_id: CustomBlockId) -> Option<ScrollHandle> {
        self.mounted_tables
            .get(&block_id)
            .map(|table| table.scroll_handle.clone())
    }

    pub(crate) fn set_table_line_height(&self, block_id: CustomBlockId, line_height: Pixels) {
        if let Some(table) = self.mounted_tables.get(&block_id) {
            table.line_height.set(line_height);
        }
    }

    pub(crate) fn tables_intersecting_range(
        &self,
        range: &Range<Anchor>,
        snapshot: &MultiBufferSnapshot,
    ) -> Vec<CustomBlockId> {
        if self.mounted_tables.is_empty() {
            return Vec::new();
        }
        let match_start = range.start.to_offset(snapshot).0;
        let match_end = range.end.to_offset(snapshot).0;
        self.mounted_tables
            .iter()
            .filter_map(|(&block_id, table)| {
                let table_start = table.table_range.start.to_offset(snapshot).0;
                let table_end = table.table_range.end.to_offset(snapshot).0;
                match_intersects_table(match_start, match_end, table_start, table_end)
                    .then_some(block_id)
            })
            .collect()
    }

    pub(crate) fn cell_tint(
        &self,
        block_id: CustomBlockId,
        position: TableCellPosition,
    ) -> CellSearchTint {
        if !self.has_active_search() {
            return CellSearchTint::None;
        }
        self.mounted_tables
            .get(&block_id)
            .and_then(|table| table.cell(position))
            .map_or(CellSearchTint::None, |cell| {
                cell.tint_kind(self.active_match_index)
            })
    }

    pub(crate) fn piece_has_highlights(
        &self,
        block_id: CustomBlockId,
        position: TableCellPosition,
        piece_index: usize,
    ) -> bool {
        if !self.has_active_search() {
            return false;
        }
        self.mounted_tables
            .get(&block_id)
            .and_then(|table| table.cell(position))
            .and_then(|cell| {
                cell.pieces
                    .iter()
                    .find(|piece| piece.piece_index == piece_index)
            })
            .is_some_and(|piece| !piece.highlights.is_empty())
    }

    pub(crate) fn pending_fallback_target(
        &self,
        block_id: CustomBlockId,
    ) -> Option<FallbackBoundsTarget> {
        let pending = self.pending_reveal.as_ref()?;
        if let Some((cell_block_id, position)) = pending.first_cell {
            (cell_block_id == block_id).then_some(FallbackBoundsTarget::Cell(position))
        } else {
            (pending.first_table_id == block_id).then_some(FallbackBoundsTarget::TableBoundary)
        }
    }

    pub(crate) fn on_buffer_edited(&mut self) {
        self.buffer_edit_epoch += 1;
        self.recent_reveal = None;
        for table in self.mounted_tables.values_mut() {
            for cell in &mut table.cells {
                for piece in &mut cell.pieces {
                    piece.local_visibility.fill(HighlightVisibility::Pending);
                }
            }
        }
        if let Some(pending) = &mut self.pending_reveal {
            pending.first_cell_bounds = None;
            pending.table_bounds = None;
            for candidate in &mut pending.candidates {
                candidate.state = CandidateState::Pending;
            }
        }
    }

    pub(crate) fn detach_pending_reveal_for_removal(
        &mut self,
        block_ids: &collections::HashSet<CustomBlockId>,
    ) -> Option<(u64, u64, usize, Range<Anchor>, bool)> {
        let should_detach = self.pending_reveal.as_ref().is_some_and(|pending| {
            pending.generation == self.generation
                && pending
                    .block_ids
                    .iter()
                    .any(|block_id| block_ids.contains(block_id))
        });
        if !should_detach {
            return None;
        }
        let pending = self.pending_reveal.take()?;
        let use_mapped_highlights = !self.matches.is_empty();
        Some((
            pending.generation,
            pending.activation_id,
            pending.global_match_index,
            pending.anchor_range,
            use_mapped_highlights,
        ))
    }

    pub(crate) fn rebind_pending_reveal(
        &mut self,
        detached: (u64, u64, usize, Range<Anchor>, bool),
        mounted_rows: &HashMap<CustomBlockId, u32>,
        snapshot: &MultiBufferSnapshot,
    ) -> Option<(u64, u64, CustomBlockId)> {
        let (generation, activation_id, global_match_index, anchor_range, use_mapped_highlights) =
            detached;
        if generation != self.generation || !self.search_active {
            return None;
        }
        let pending = self.build_pending_reveal(
            generation,
            activation_id,
            global_match_index,
            anchor_range,
            use_mapped_highlights,
            mounted_rows,
            snapshot,
        )?;
        let target_block_id = pending.active_block_id;
        self.pending_reveal = Some(pending);
        Some((generation, activation_id, target_block_id))
    }

    pub(crate) fn recent_reveal_block_id(&self) -> Option<CustomBlockId> {
        if self.pending_reveal.is_some() {
            return None;
        }
        self.recent_reveal.as_ref().map(|recent| recent.block_id)
    }

    /// Evaluates whether a completed reveal may re-arm after blocks above the
    /// table were inserted or resized. If the user has scrolled either the
    /// document vertically or the table horizontally, edited the buffer, or
    /// changed the search, the completed reveal is discarded so later layout
    /// changes never undo manual scrolling.
    pub(crate) fn should_rearm_recent_reveal(
        &mut self,
        current_row: Option<u32>,
        current_scroll_y: f64,
        current_edit_epoch: usize,
    ) -> bool {
        if self.pending_reveal.is_some() {
            return false;
        }
        let Some(recent) = self.recent_reveal.as_ref() else {
            return false;
        };
        let current_table_scroll_x = self
            .mounted_tables
            .get(&recent.block_id)
            .map(|table| table.scroll_handle.offset().x);
        let invalidated = recent.rearm_count >= 4
            || recent.generation != self.generation
            || recent.edit_epoch != current_edit_epoch
            || (current_scroll_y - recent.scroll_y).abs() >= 0.01
            || current_table_scroll_x.is_none_or(|x| (x - recent.table_scroll_x).abs() > px(0.5));
        if invalidated {
            self.recent_reveal = None;
            return false;
        }
        current_row.is_some_and(|row| row > recent.block_row)
    }

    /// Re-arms a completed reveal after [`Self::should_rearm_recent_reveal`]
    /// confirmed the table was pushed downward without manual scrolling.
    pub(crate) fn rearm_recent_reveal(
        &mut self,
        mounted_rows: &HashMap<CustomBlockId, u32>,
        snapshot: &MultiBufferSnapshot,
    ) -> Option<(u64, u64, CustomBlockId)> {
        if self.pending_reveal.is_some() {
            return None;
        }
        let recent = self.recent_reveal.as_mut()?;
        recent.rearm_count += 1;
        let generation = recent.generation;
        let activation_id = recent.activation_id;
        let global_match_index = recent.global_match_index;
        let anchor_range = recent.anchor_range.clone();
        let use_mapped_highlights = recent.use_mapped_highlights;
        let pending = self.build_pending_reveal(
            generation,
            activation_id,
            global_match_index,
            anchor_range,
            use_mapped_highlights,
            mounted_rows,
            snapshot,
        )?;
        let target_block_id = pending.active_block_id;
        self.pending_reveal = Some(pending);
        Some((generation, activation_id, target_block_id))
    }

    #[allow(clippy::too_many_arguments)]
    fn build_pending_reveal(
        &self,
        generation: u64,
        activation_id: u64,
        global_match_index: usize,
        anchor_range: Range<Anchor>,
        use_mapped_highlights: bool,
        mounted_rows: &HashMap<CustomBlockId, u32>,
        snapshot: &MultiBufferSnapshot,
    ) -> Option<PendingTableReveal> {
        let match_start = anchor_range.start.to_offset(snapshot).0;
        let match_end = anchor_range.end.to_offset(snapshot).0;

        let mut intersecting_tables: Vec<(usize, CustomBlockId)> = self
            .mounted_tables
            .iter()
            .filter_map(|(&block_id, table)| {
                if !mounted_rows.contains_key(&block_id) {
                    return None;
                }
                let table_start = table.table_range.start.to_offset(snapshot).0;
                let table_end = table.table_range.end.to_offset(snapshot).0;
                match_intersects_table(match_start, match_end, table_start, table_end)
                    .then_some((table_start, block_id))
            })
            .collect();
        intersecting_tables.sort_by_key(|&(start, block_id)| (start, block_id.0));

        let &(_, first_table_id) = intersecting_tables.first()?;

        let mut block_ids = Vec::with_capacity(intersecting_tables.len());
        let mut candidates = Vec::new();
        let mut candidate_index_by_piece = HashMap::default();
        let mut first_cell = None;
        for (_, block_id) in intersecting_tables {
            block_ids.push(block_id);
            let Some(table) = self.mounted_tables.get(&block_id) else {
                continue;
            };
            for cell in &table.cells {
                let cell_start = cell.range.start.to_offset(snapshot).0;
                let cell_end = cell.range.end.to_offset(snapshot).0;
                let cell_has_match = if use_mapped_highlights {
                    cell.mapped_matches.contains(&global_match_index)
                        || cell.unmapped_matches.contains(&global_match_index)
                } else if match_start == match_end {
                    cell_start <= match_start && match_start < cell_end
                } else {
                    match_start.max(cell_start) < match_end.min(cell_end)
                };
                if cell_has_match && first_cell.is_none() {
                    first_cell = Some((block_id, cell.position));
                }
                if use_mapped_highlights {
                    for piece in &cell.pieces {
                        if let Some(local_range) = piece.local_span_for_global(global_match_index) {
                            let candidate_ix = candidates.len();
                            candidate_index_by_piece
                                .insert((block_id, cell.position, piece.piece_index), candidate_ix);
                            candidates.push(RevealCandidate {
                                block_id,
                                cell_position: cell.position,
                                target: CandidateTarget::HighlightSpan(local_range),
                                state: CandidateState::Pending,
                            });
                        }
                    }
                } else if cell_has_match && match_start < match_end {
                    let clip_start = match_start.max(cell_start);
                    let clip_end = match_end.min(cell_end);
                    if clip_start < clip_end {
                        let cell_rel = (clip_start - cell_start)..(clip_end - cell_start);
                        for piece in &cell.pieces {
                            let mapped = map_cell_range_to_piece(cell_rel.clone(), &piece.spans);
                            if !mapped.is_empty() {
                                let candidate_ix = candidates.len();
                                candidate_index_by_piece.insert(
                                    (block_id, cell.position, piece.piece_index),
                                    candidate_ix,
                                );
                                candidates.push(RevealCandidate {
                                    block_id,
                                    cell_position: cell.position,
                                    target: CandidateTarget::Unhighlighted(mapped),
                                    state: CandidateState::Pending,
                                });
                            }
                        }
                    }
                }
            }
        }

        let initial_block_id = candidates
            .first()
            .map(|candidate| candidate.block_id)
            .or_else(|| first_cell.map(|(block_id, _)| block_id))
            .unwrap_or(first_table_id);

        Some(PendingTableReveal {
            generation,
            activation_id,
            global_match_index,
            anchor_range,
            use_mapped_highlights,
            block_ids,
            active_block_id: initial_block_id,
            first_table_id,
            candidates,
            candidate_index_by_piece,
            first_cell,
            first_cell_bounds: None,
            table_bounds: None,
            scrolled_to_block: None,
        })
    }

    fn collect_mounted_rows(
        &self,
        editor: &Editor,
        cx: &mut Context<Editor>,
    ) -> HashMap<CustomBlockId, u32> {
        self.mounted_tables
            .keys()
            .filter_map(|&block_id| Some((block_id, editor.row_for_block(block_id, cx)?.0)))
            .collect()
    }

    pub(crate) fn register_table(
        &mut self,
        block_id: CustomBlockId,
        table: MountedTable,
        snapshot: &MultiBufferSnapshot,
        cx: &mut Context<Editor>,
    ) {
        self.mounted_tables.insert(block_id, table);
        if self.has_active_search() {
            let matches = self.matches.clone();
            let active = self.active_match_index;
            if let Some(table) = self.mounted_tables.get_mut(&block_id) {
                apply_matches_to_table(table, &matches, active, snapshot, cx);
            }
        }
    }

    pub(crate) fn remove_tables(
        &mut self,
        block_ids: &collections::HashSet<CustomBlockId>,
        cx: &mut Context<Editor>,
    ) {
        for block_id in block_ids {
            if let Some(table) = self.mounted_tables.remove(block_id) {
                clear_table_highlights(&table, cx);
            }
            if self
                .pending_reveal
                .as_ref()
                .is_some_and(|pending| pending.block_ids.contains(block_id))
            {
                self.pending_reveal = None;
            }
        }
    }

    pub(crate) fn clear_mounted_tables(&mut self, cx: &mut Context<Editor>) {
        for (_, table) in self.mounted_tables.drain() {
            clear_table_highlights(&table, cx);
        }
        self.pending_reveal = None;
        self.recent_reveal = None;
    }

    pub(crate) fn refresh_after_recompute(
        &mut self,
        snapshot: &MultiBufferSnapshot,
        cx: &mut Context<Editor>,
    ) {
        if !self.has_active_search() {
            return;
        }
        if self.last_resolved_edit_epoch == Some(self.buffer_edit_epoch) {
            return;
        }
        let matches = self.matches.clone();
        let active = self.active_match_index;
        for table in self.mounted_tables.values_mut() {
            apply_matches_to_table(table, &matches, active, snapshot, cx);
        }
        self.last_resolved_edit_epoch = Some(self.buffer_edit_epoch);
    }

    /// Synchronizes stored matches and active index across mounted tables.
    /// Returns true if any table highlight or active index changed.
    fn sync_matches(
        &mut self,
        matches: &[Range<Anchor>],
        active_match_index: Option<usize>,
        snapshot: &MultiBufferSnapshot,
        cx: &mut Context<Editor>,
    ) -> bool {
        let matches_unchanged = self.matches.as_slice() == matches
            && self.last_resolved_edit_epoch == Some(self.buffer_edit_epoch);

        if matches_unchanged {
            if self.active_match_index != active_match_index {
                self.active_match_index = active_match_index;
                for table in self.mounted_tables.values_mut() {
                    update_table_active_match(table, active_match_index, cx);
                }
                return true;
            }
            return false;
        }

        self.matches = matches.to_vec();
        self.active_match_index = active_match_index;
        for table in self.mounted_tables.values_mut() {
            apply_matches_to_table(table, &self.matches, active_match_index, snapshot, cx);
        }
        self.last_resolved_edit_epoch = Some(self.buffer_edit_epoch);
        true
    }

    pub(crate) fn handle_event(
        &mut self,
        event: &BufferSearchEvent<'_>,
        editor: &mut Editor,
        window: &mut Window,
        cx: &mut Context<Editor>,
    ) {
        match event {
            BufferSearchEvent::SearchStarted { query } => {
                self.search_active = true;
                let owned = OwnedSearchQuery::from_ref(query);
                if self.last_query.as_ref() != Some(&owned) {
                    self.generation += 1;
                    self.pending_reveal = None;
                    self.recent_reveal = None;
                    self.last_query = Some(owned);
                }
            }
            BufferSearchEvent::MatchesCleared => {
                self.generation += 1;
                self.search_active = false;
                self.last_query = None;
                self.matches.clear();
                self.active_match_index = None;
                self.pending_reveal = None;
                self.recent_reveal = None;
                self.last_resolved_edit_epoch = None;
                for table in self.mounted_tables.values_mut() {
                    clear_table_state_and_highlights(table, cx);
                }
                cx.notify();
            }
            BufferSearchEvent::MatchesUpdated {
                matches,
                active_match_index,
            } => {
                self.search_active = !matches.is_empty();
                let snapshot = editor.buffer().read(cx).snapshot(cx);
                let match_for_anchor = |anchor_range: &Range<Anchor>| {
                    let ix = (*active_match_index)?;
                    let range = matches.get(ix)?;
                    let same_target = range.start.to_offset(&snapshot)
                        == anchor_range.start.to_offset(&snapshot)
                        && range.end.to_offset(&snapshot) == anchor_range.end.to_offset(&snapshot);
                    same_target.then(|| (ix, range.clone()))
                };

                let matched_pending = self
                    .pending_reveal
                    .as_ref()
                    .and_then(|pending| match_for_anchor(&pending.anchor_range));
                if self.pending_reveal.is_some() && matched_pending.is_none() {
                    self.pending_reveal = None;
                }

                // Apply the same active-target check to `recent_reveal` so a
                // passive switch to another match (e.g. prose) clears it and
                // prevents a later block resize from jumping back to the old table.
                let matched_recent = self
                    .recent_reveal
                    .as_ref()
                    .and_then(|recent| match_for_anchor(&recent.anchor_range));
                if let Some((new_ix, new_anchor_range)) = matched_recent {
                    if let Some(recent) = &mut self.recent_reveal {
                        recent.global_match_index = new_ix;
                        recent.anchor_range = new_anchor_range;
                        recent.use_mapped_highlights = !matches.is_empty();
                    }
                } else {
                    self.recent_reveal = None;
                }

                let changed = self.sync_matches(matches, *active_match_index, &snapshot, cx);

                if let Some((new_ix, new_anchor_range)) = matched_pending
                    && let Some(existing) = self.pending_reveal.take()
                {
                    if changed || new_ix != existing.global_match_index {
                        let mounted_rows = self.collect_mounted_rows(editor, cx);
                        let rebuilt = self.build_pending_reveal(
                            existing.generation,
                            existing.activation_id,
                            new_ix,
                            new_anchor_range,
                            !self.matches.is_empty(),
                            &mounted_rows,
                            &snapshot,
                        );
                        self.pending_reveal = rebuilt;
                    } else {
                        self.pending_reveal = Some(existing);
                    }
                }

                if changed {
                    cx.notify();
                }
            }
            BufferSearchEvent::MatchActivated {
                matches,
                active_match_index,
            } => {
                if !self.search_active || *active_match_index >= matches.len() {
                    return;
                }
                self.activation_id += 1;
                self.recent_reveal = None;

                let snapshot = editor.buffer().read(cx).snapshot(cx);
                let use_mapped_highlights =
                    editor.has_background_highlights(editor::HighlightKey::BufferSearchHighlights);
                if use_mapped_highlights {
                    self.sync_matches(matches, Some(*active_match_index), &snapshot, cx);
                }

                let anchor_range = matches[*active_match_index].clone();
                let mounted_rows = self.collect_mounted_rows(editor, cx);
                let Some(mut pending) = self.build_pending_reveal(
                    self.generation,
                    self.activation_id,
                    *active_match_index,
                    anchor_range,
                    use_mapped_highlights,
                    &mounted_rows,
                    &snapshot,
                ) else {
                    // Activation in prose or a non-rendered table supersedes any pending table scroll.
                    self.pending_reveal = None;
                    return;
                };

                let initial_block_id = pending.active_block_id;
                let scrolled = editor.ensure_block_visible_for_layout(initial_block_id, window, cx);
                if scrolled {
                    pending.scrolled_to_block = Some(initial_block_id);
                }
                self.pending_reveal = Some(pending);
                cx.notify();
            }
        }
    }

    pub(crate) fn on_piece_parsed(
        &mut self,
        block_id: CustomBlockId,
        cell_position: TableCellPosition,
        piece_index: usize,
        cx: &mut Context<Editor>,
    ) {
        let Some(table) = self.mounted_tables.get_mut(&block_id) else {
            return;
        };
        let Some(cell) = table.cell_mut(cell_position) else {
            return;
        };
        let Some(piece) = cell
            .pieces
            .iter_mut()
            .find(|piece| piece.piece_index == piece_index)
        else {
            return;
        };
        if !piece.parse_completed && piece.markdown.read(cx).is_parsed_current() {
            piece.parse_completed = true;
            cx.notify();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CallbackValidation {
    can_drive_reveal: bool,
}

fn validate_layout_callback(
    state: &TableSearchState,
    current_edit_epoch: usize,
    ctx: LayoutCallbackContext,
) -> Option<CallbackValidation> {
    if state.generation != ctx.generation || current_edit_epoch != ctx.edit_epoch {
        return None;
    }
    let can_drive_reveal = state.pending_reveal.as_ref().is_some_and(|pending| {
        pending.active_block_id == ctx.block_id
            && pending.generation == ctx.generation
            && Some(pending.activation_id) == ctx.activation_id
    });
    Some(CallbackValidation { can_drive_reveal })
}

pub(crate) fn match_intersects_table(
    match_start: usize,
    match_end: usize,
    table_start: usize,
    table_end: usize,
) -> bool {
    if match_start == match_end {
        table_start <= match_start && match_start <= table_end
    } else {
        match_start < table_end && table_start < match_end
    }
}

fn clear_table_highlights(table: &MountedTable, cx: &mut Context<Editor>) {
    for cell in &table.cells {
        for piece in &cell.pieces {
            piece
                .markdown
                .update(cx, |md, cx| md.clear_search_highlights(cx));
        }
    }
}

fn clear_table_state_and_highlights(table: &mut MountedTable, cx: &mut Context<Editor>) {
    for cell in &mut table.cells {
        cell.unmapped_matches.clear();
        cell.mapped_matches.clear();
        for piece in &mut cell.pieces {
            piece.highlights.clear();
            piece.global_to_local.clear();
            piece.active_local_span = None;
            piece.local_visibility.clear();
            piece
                .markdown
                .update(cx, |md, cx| md.clear_search_highlights(cx));
        }
    }
}

fn update_table_active_match(
    table: &mut MountedTable,
    active_match_index: Option<usize>,
    cx: &mut Context<Editor>,
) {
    for cell in &mut table.cells {
        for piece in &mut cell.pieces {
            let new_active = active_match_index.and_then(|ix| piece.local_span_for_global(ix));
            if piece.active_local_span != new_active {
                piece.active_local_span = new_active.clone();
                apply_active_span_to_markdown(&piece.markdown, new_active, cx);
            }
        }
    }
}

fn apply_active_span_to_markdown(
    markdown: &Entity<Markdown>,
    active: Option<Range<usize>>,
    cx: &mut Context<Editor>,
) {
    markdown.update(cx, |md, cx| match active {
        None => md.set_active_search_highlight(None, cx),
        Some(span) if span.len() == 1 => md.set_active_search_highlight(Some(span.start), cx),
        Some(span) => md.set_active_search_highlight_range(Some(span), cx),
    });
}

fn apply_highlights_to_markdown(
    markdown: &Entity<Markdown>,
    highlights: Vec<Range<usize>>,
    active: Option<Range<usize>>,
    cx: &mut Context<Editor>,
) {
    markdown.update(cx, |md, cx| {
        if highlights.is_empty() {
            md.clear_search_highlights(cx);
        } else {
            match active {
                None => md.set_search_highlights(highlights, None, cx),
                Some(span) if span.len() == 1 => {
                    md.set_search_highlights(highlights, Some(span.start), cx)
                }
                Some(span) => {
                    md.set_search_highlights_with_active_range(highlights, Some(span), cx)
                }
            }
        }
    });
}

fn apply_matches_to_table(
    table: &mut MountedTable,
    matches: &[Range<Anchor>],
    active_match_index: Option<usize>,
    snapshot: &MultiBufferSnapshot,
    cx: &mut Context<Editor>,
) {
    let table_start = table.table_range.start.to_offset(snapshot).0;
    let table_end = table.table_range.end.to_offset(snapshot).0;

    // Binary search for the first match that could intersect this table.
    let first_candidate = matches.partition_point(|range| {
        let m_end = range.end.to_offset(snapshot).0;
        let m_start = range.start.to_offset(snapshot).0;
        if m_start == m_end {
            m_start < table_start
        } else {
            m_end <= table_start
        }
    });

    let mut table_matches: Vec<(usize, usize, usize)> = Vec::new();
    for (offset, anchor_range) in matches[first_candidate..].iter().enumerate() {
        let m_start = anchor_range.start.to_offset(snapshot).0;
        let m_end = anchor_range.end.to_offset(snapshot).0;
        if m_start > table_end {
            break;
        }
        if match_intersects_table(m_start, m_end, table_start, table_end) {
            table_matches.push((first_candidate + offset, m_start, m_end));
        }
    }

    // Two-pointer sweep across sorted cells and sorted matches in reading order,
    // retaining matches that span across multiple cells.
    let mut match_cursor = 0;
    let mut spanning_matches: Vec<(usize, usize, usize)> = Vec::new();

    for cell in &mut table.cells {
        cell.unmapped_matches.clear();
        cell.mapped_matches.clear();

        let cell_start = cell.range.start.to_offset(snapshot).0;
        let cell_end = cell.range.end.to_offset(snapshot).0;

        // Drop previously active matches that ended before this cell.
        spanning_matches.retain(|&(_, m_start, m_end)| {
            if m_start == m_end {
                m_start >= cell_start
            } else {
                m_end > cell_start
            }
        });

        // Advance cursor past matches completely before this cell, then collect
        // all matches starting before `cell_end` (or at `cell_start` for empty).
        while match_cursor < table_matches.len() {
            let (global_ix, m_start, m_end) = table_matches[match_cursor];
            if (m_start == m_end && m_start < cell_start)
                || (m_start < m_end && m_end <= cell_start)
            {
                match_cursor += 1;
                continue;
            }
            if m_start >= cell_end {
                break;
            }
            spanning_matches.push((global_ix, m_start, m_end));
            match_cursor += 1;
        }

        let mut per_piece_fragments: Vec<Vec<(usize, Range<usize>)>> =
            vec![Vec::new(); cell.pieces.len()];

        for &(global_ix, m_start, m_end) in &spanning_matches {
            if m_start == m_end {
                if cell_start <= m_start && m_start < cell_end {
                    cell.unmapped_matches.push(global_ix);
                }
                continue;
            }
            let clip_start = m_start.max(cell_start);
            let clip_end = m_end.min(cell_end);
            if clip_start >= clip_end {
                continue;
            }
            let cell_rel = (clip_start - cell_start)..(clip_end - cell_start);
            let mut any_mapped = false;
            for (piece_slot, piece) in cell.pieces.iter().enumerate() {
                let mapped = map_cell_range_to_piece(cell_rel.clone(), &piece.spans);
                if !mapped.is_empty() {
                    any_mapped = true;
                    for piece_range in mapped {
                        per_piece_fragments[piece_slot].push((global_ix, piece_range));
                    }
                }
            }
            if any_mapped {
                cell.mapped_matches.push(global_ix);
            } else {
                cell.unmapped_matches.push(global_ix);
            }
        }

        for (piece, mut raw_fragments) in cell.pieces.iter_mut().zip(per_piece_fragments) {
            raw_fragments.sort_by_key(|(global_ix, range)| (range.start, range.end, *global_ix));
            let mut merged: Vec<(usize, Range<usize>)> = Vec::new();
            for (global_ix, range) in raw_fragments {
                if range.start >= range.end {
                    continue;
                }
                if let Some((last_global, last_range)) = merged.last_mut()
                    && *last_global == global_ix
                    && range.start <= last_range.end
                {
                    last_range.end = last_range.end.max(range.end);
                } else {
                    merged.push((global_ix, range));
                }
            }

            let mut highlights = Vec::with_capacity(merged.len());
            let mut global_to_local: Vec<(usize, Range<usize>)> = Vec::new();
            for (local_ix, (global_ix, range)) in merged.into_iter().enumerate() {
                highlights.push(range);
                if let Some((last_global, last_span)) = global_to_local.last_mut()
                    && *last_global == global_ix
                {
                    last_span.end = local_ix + 1;
                } else {
                    global_to_local.push((global_ix, local_ix..local_ix + 1));
                }
            }

            let new_active = active_match_index.and_then(|ix| {
                global_to_local
                    .iter()
                    .find_map(|(g, span)| (*g == ix).then(|| span.clone()))
            });

            if piece.highlights != highlights {
                piece.highlights = highlights.clone();
                piece.global_to_local = global_to_local;
                piece.active_local_span = new_active.clone();
                piece.local_visibility = vec![HighlightVisibility::Pending; highlights.len()];
                apply_highlights_to_markdown(&piece.markdown, highlights, new_active, cx);
            } else {
                piece.global_to_local = global_to_local;
                if piece.active_local_span != new_active {
                    piece.active_local_span = new_active.clone();
                    apply_active_span_to_markdown(&piece.markdown, new_active, cx);
                }
            }
        }
    }
}

pub(crate) fn current_edit_epoch(editor: &Editor, cx: &App) -> usize {
    editor.buffer().read(cx).snapshot(cx).edit_count()
}

pub(crate) fn handle_piece_highlights_layout(
    editor: &mut Editor,
    ctx: LayoutCallbackContext,
    cell_position: TableCellPosition,
    piece_index: usize,
    bounds_per_highlight: &[Vec<Bounds<Pixels>>],
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    let viewport_height = editor.last_bounds().map(|bounds| bounds.size.height);
    let current_edit_epoch = current_edit_epoch(editor, cx);
    let mut tint_changed = false;
    let mut reveal_action: Option<RevealEvaluation> = None;

    {
        let Some(addon) = editor.addon_mut::<LivePreviewAddon>() else {
            return;
        };
        let state = &mut addon.table_search;
        let Some(validation) = validate_layout_callback(state, current_edit_epoch, ctx) else {
            return;
        };
        let Some(table) = state.mounted_tables.get_mut(&ctx.block_id) else {
            return;
        };
        let active_match_index = state.active_match_index;
        let line_height = table.line_height.get();
        let Some(cell) = table.cell_mut(cell_position) else {
            return;
        };
        let old_tint = cell.tint_kind(active_match_index);
        let Some(piece) = cell
            .pieces
            .iter_mut()
            .find(|piece| piece.piece_index == piece_index)
        else {
            return;
        };
        if piece.highlights.len() != bounds_per_highlight.len() {
            return;
        }
        for (ix, bounds_list) in bounds_per_highlight.iter().enumerate() {
            let visibility = if bounds_list.is_empty() {
                HighlightVisibility::Hidden
            } else {
                HighlightVisibility::Visible
            };
            if let Some(slot) = piece.local_visibility.get_mut(ix) {
                *slot = visibility;
            }
        }
        if cell.tint_kind(active_match_index) != old_tint {
            tint_changed = true;
        }

        if validation.can_drive_reveal
            && let Some(pending) = &mut state.pending_reveal
        {
            if let Some(&candidate_ix) =
                pending
                    .candidate_index_by_piece
                    .get(&(ctx.block_id, cell_position, piece_index))
                && let Some(candidate) = pending.candidates.get_mut(candidate_ix)
                && let CandidateTarget::HighlightSpan(local_range) = &candidate.target
            {
                let mut collected = Vec::new();
                for local_ix in local_range.clone() {
                    if let Some(list) = bounds_per_highlight.get(local_ix) {
                        collected.extend(list.iter().copied());
                    }
                }
                candidate.state = if collected.is_empty() {
                    CandidateState::Hidden
                } else {
                    CandidateState::Visible(collected)
                };
            }
            reveal_action = Some(evaluate_pending_reveal(
                pending,
                viewport_height,
                line_height,
            ));
        }
    }

    if let Some(evaluation) = reveal_action {
        dispatch_reveal_evaluation(editor, ctx, evaluation, window, cx);
    }
    if tint_changed {
        cx.notify();
    }
}

pub(crate) fn handle_unhighlighted_piece_layout(
    editor: &mut Editor,
    ctx: LayoutCallbackContext,
    cell_position: TableCellPosition,
    piece_index: usize,
    bounds_per_range: &[Vec<Bounds<Pixels>>],
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    let viewport_height = editor.last_bounds().map(|bounds| bounds.size.height);
    let current_edit_epoch = current_edit_epoch(editor, cx);
    let reveal_action = {
        let Some(addon) = editor.addon_mut::<LivePreviewAddon>() else {
            return;
        };
        let state = &mut addon.table_search;
        let Some(validation) = validate_layout_callback(state, current_edit_epoch, ctx) else {
            return;
        };
        if !validation.can_drive_reveal {
            return;
        }
        let line_height = state
            .mounted_tables
            .get(&ctx.block_id)
            .map_or(px(20.), |table| table.line_height.get());
        let Some(pending) = &mut state.pending_reveal else {
            return;
        };
        let Some(&candidate_ix) =
            pending
                .candidate_index_by_piece
                .get(&(ctx.block_id, cell_position, piece_index))
        else {
            return;
        };
        let Some(candidate) = pending.candidates.get_mut(candidate_ix) else {
            return;
        };
        if !matches!(candidate.target, CandidateTarget::Unhighlighted(_)) {
            return;
        }
        let mut collected = Vec::new();
        for list in bounds_per_range {
            collected.extend(list.iter().copied());
        }
        candidate.state = if collected.is_empty() {
            CandidateState::Hidden
        } else {
            CandidateState::Visible(collected)
        };
        evaluate_pending_reveal(pending, viewport_height, line_height)
    };

    dispatch_reveal_evaluation(editor, ctx, reveal_action, window, cx);
}

pub(crate) fn handle_active_cell_bounds_layout(
    editor: &mut Editor,
    ctx: LayoutCallbackContext,
    cell_position: TableCellPosition,
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    let viewport_height = editor.last_bounds().map(|b| b.size.height);
    let current_edit_epoch = current_edit_epoch(editor, cx);
    let reveal_action = {
        let Some(addon) = editor.addon_mut::<LivePreviewAddon>() else {
            return;
        };
        let state = &mut addon.table_search;
        let Some(validation) = validate_layout_callback(state, current_edit_epoch, ctx) else {
            return;
        };
        if !validation.can_drive_reveal {
            return;
        }
        let line_height = state
            .mounted_tables
            .get(&ctx.block_id)
            .map_or(px(20.), |table| table.line_height.get());
        let Some(pending) = &mut state.pending_reveal else {
            return;
        };
        let mut matched_any = false;
        for candidate in &mut pending.candidates {
            if candidate.block_id == ctx.block_id && candidate.cell_position == cell_position {
                candidate.state = CandidateState::Visible(vec![bounds]);
                matched_any = true;
            }
        }
        if !matched_any {
            return;
        }
        evaluate_pending_reveal(pending, viewport_height, line_height)
    };

    dispatch_reveal_evaluation(editor, ctx, reveal_action, window, cx);
}

pub(crate) fn handle_fallback_bounds_layout(
    editor: &mut Editor,
    ctx: LayoutCallbackContext,
    target: FallbackBoundsTarget,
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    let viewport_height = editor.last_bounds().map(|b| b.size.height);
    let current_edit_epoch = current_edit_epoch(editor, cx);
    let reveal_action = {
        let Some(addon) = editor.addon_mut::<LivePreviewAddon>() else {
            return;
        };
        let state = &mut addon.table_search;
        let Some(validation) = validate_layout_callback(state, current_edit_epoch, ctx) else {
            return;
        };
        if !validation.can_drive_reveal {
            return;
        }
        let line_height = state
            .mounted_tables
            .get(&ctx.block_id)
            .map_or(px(20.), |table| table.line_height.get());

        // Never cache pre-parse cell bounds while any mapped candidate in this
        // block is still pending layout or while any Markdown piece in the
        // target cell is still parsing.
        let cell_still_parsing = match target {
            FallbackBoundsTarget::Cell(position) => state
                .mounted_tables
                .get(&ctx.block_id)
                .and_then(|table| table.cell(position))
                .is_some_and(|cell| {
                    cell.pieces
                        .iter()
                        .any(|piece| !piece.markdown.read(cx).is_parsed_current())
                }),
            FallbackBoundsTarget::TableBoundary => false,
        };
        if cell_still_parsing {
            return;
        }

        let Some(pending) = &mut state.pending_reveal else {
            return;
        };
        let has_pending_candidates_in_block = pending
            .candidates
            .iter()
            .any(|c| c.block_id == ctx.block_id && matches!(c.state, CandidateState::Pending));
        if has_pending_candidates_in_block {
            return;
        }

        match target {
            FallbackBoundsTarget::Cell(position)
                if pending.first_cell == Some((ctx.block_id, position)) =>
            {
                pending.first_cell_bounds = Some(bounds);
            }
            FallbackBoundsTarget::TableBoundary if pending.first_table_id == ctx.block_id => {
                pending.table_bounds = Some(bounds);
            }
            _ => return,
        }
        evaluate_pending_reveal(pending, viewport_height, line_height)
    };

    dispatch_reveal_evaluation(editor, ctx, reveal_action, window, cx);
}

fn dispatch_reveal_evaluation(
    editor: &mut Editor,
    ctx: LayoutCallbackContext,
    evaluation: RevealEvaluation,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    match evaluation {
        RevealEvaluation::Ready(target_block_id, target_bounds) => {
            apply_table_reveal(editor, ctx, target_block_id, target_bounds, window, cx);
        }
        RevealEvaluation::NeedsBlockLayout(needed_block_id) => {
            ensure_block_visible_for_layout(editor, ctx, needed_block_id, window, cx);
        }
        RevealEvaluation::Waiting => {}
    }
}

pub(crate) fn post_apply_decorations_reveal(
    editor: &mut Editor,
    detached_pending: Option<(u64, u64, usize, Range<Anchor>, bool)>,
    inserted_any_blocks: bool,
    snapshot: &MultiBufferSnapshot,
    cx: &mut Context<Editor>,
) -> Option<(gpui::AnyWindowHandle, u64, u64, CustomBlockId)> {
    // Fast path: when Find has no detached, pending, or recent reveal, avoid
    // scanning mounted table rows on every cursor/selection change.
    let (pending_target, recent_block_id) = {
        let addon = editor.addon::<LivePreviewAddon>()?;
        let state = &addon.table_search;
        if detached_pending.is_none()
            && state.pending_reveal.is_none()
            && state.recent_reveal.is_none()
        {
            return None;
        }
        let pending = state.pending_reveal.as_ref().map(|p| {
            (
                addon.window_handle,
                p.generation,
                p.activation_id,
                p.active_block_id,
            )
        });
        (pending, state.recent_reveal_block_id())
    };

    if let Some(detached) = detached_pending {
        let mounted_ids: Vec<CustomBlockId> = editor
            .addon::<LivePreviewAddon>()
            .map(|addon| addon.table_search.mounted_tables.keys().copied().collect())
            .unwrap_or_default();
        let mounted_rows: HashMap<CustomBlockId, u32> = mounted_ids
            .into_iter()
            .filter_map(|block_id| Some((block_id, editor.row_for_block(block_id, cx)?.0)))
            .collect();
        let addon = editor.addon_mut::<LivePreviewAddon>()?;
        let window_handle = addon.window_handle;
        return addon
            .table_search
            .rebind_pending_reveal(detached, &mounted_rows, snapshot)
            .map(|(generation, activation_id, block_id)| {
                (window_handle, generation, activation_id, block_id)
            });
    }

    if inserted_any_blocks
        && let Some((window_handle, generation, activation_id, block_id)) = pending_target
    {
        return editor
            .row_for_block(block_id, cx)
            .map(|_| (window_handle, generation, activation_id, block_id));
    }

    if pending_target.is_none()
        && let Some(recent_block_id) = recent_block_id
    {
        let current_scroll_y = editor.scroll_position(cx).y;
        let current_row = editor.row_for_block(recent_block_id, cx).map(|row| row.0);
        let should_rearm = editor.addon_mut::<LivePreviewAddon>().is_some_and(|addon| {
            addon.table_search.should_rearm_recent_reveal(
                current_row,
                current_scroll_y,
                snapshot.edit_count(),
            )
        });
        if !should_rearm {
            return None;
        }
        let mounted_ids: Vec<CustomBlockId> = editor
            .addon::<LivePreviewAddon>()
            .map(|addon| addon.table_search.mounted_tables.keys().copied().collect())
            .unwrap_or_default();
        let mounted_rows: HashMap<CustomBlockId, u32> = mounted_ids
            .into_iter()
            .filter_map(|block_id| Some((block_id, editor.row_for_block(block_id, cx)?.0)))
            .collect();
        let addon = editor.addon_mut::<LivePreviewAddon>()?;
        let window_handle = addon.window_handle;
        return addon
            .table_search
            .rearm_recent_reveal(&mounted_rows, snapshot)
            .map(|(generation, activation_id, block_id)| {
                (window_handle, generation, activation_id, block_id)
            });
    }

    None
}

pub(crate) fn on_blocks_resized(
    state: &mut TableSearchState,
    window_handle: gpui::AnyWindowHandle,
    editor: &mut Editor,
    cx: &mut Context<Editor>,
) {
    if state.pending_reveal.is_none() && state.recent_reveal.is_none() {
        return;
    }

    let scroll_target = if let Some(pending) = &state.pending_reveal {
        editor.row_for_block(pending.active_block_id, cx).map(|_| {
            (
                pending.generation,
                pending.activation_id,
                pending.active_block_id,
            )
        })
    } else if let Some(recent_block_id) = state.recent_reveal_block_id() {
        let snapshot = editor.buffer().read(cx).snapshot(cx);
        let current_scroll_y = editor.scroll_position(cx).y;
        let current_row = editor.row_for_block(recent_block_id, cx).map(|row| row.0);
        if state.should_rearm_recent_reveal(current_row, current_scroll_y, snapshot.edit_count()) {
            let mounted_rows = state.collect_mounted_rows(editor, cx);
            state.rearm_recent_reveal(&mounted_rows, &snapshot)
        } else {
            None
        }
    } else {
        None
    };

    if let Some((generation, activation_id, block_id)) = scroll_target {
        defer_ensure_pending_reveal_block_visible(
            window_handle,
            generation,
            activation_id,
            block_id,
            cx,
        );
    }
}

pub(crate) fn defer_ensure_pending_reveal_block_visible(
    window_handle: gpui::AnyWindowHandle,
    generation: u64,
    activation_id: u64,
    block_id: CustomBlockId,
    cx: &mut Context<Editor>,
) {
    let weak_editor = cx.weak_entity();
    cx.defer(move |cx| {
        window_handle
            .update(cx, |_, window, cx| {
                weak_editor
                    .update(cx, |editor, cx| {
                        ensure_pending_reveal_block_visible(
                            editor,
                            generation,
                            activation_id,
                            block_id,
                            window,
                            cx,
                        );
                    })
                    .ok();
            })
            .ok();
    });
}

fn ensure_pending_reveal_block_visible(
    editor: &mut Editor,
    generation: u64,
    activation_id: u64,
    block_id: CustomBlockId,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    let matches_pending = editor
        .addon::<LivePreviewAddon>()
        .and_then(|addon| addon.table_search.pending_reveal.as_ref())
        .is_some_and(|pending| {
            pending.generation == generation
                && pending.activation_id == activation_id
                && pending.active_block_id == block_id
        });
    if !matches_pending {
        return;
    }
    let scrolled = editor.ensure_block_visible_for_layout(block_id, window, cx);
    if scrolled
        && let Some(addon) = editor.addon_mut::<LivePreviewAddon>()
        && let Some(pending) = &mut addon.table_search.pending_reveal
        && pending.generation == generation
        && pending.activation_id == activation_id
    {
        pending.scrolled_to_block = Some(block_id);
    }
    cx.notify();
}

enum RevealEvaluation {
    Ready(CustomBlockId, Bounds<Pixels>),
    NeedsBlockLayout(CustomBlockId),
    Waiting,
}

fn evaluate_pending_reveal(
    pending: &PendingTableReveal,
    viewport_height: Option<Pixels>,
    line_height: Pixels,
) -> RevealEvaluation {
    for candidate in &pending.candidates {
        match &candidate.state {
            CandidateState::Pending => {
                return RevealEvaluation::NeedsBlockLayout(candidate.block_id);
            }
            CandidateState::Visible(bounds_list) => {
                let Some(&first) = bounds_list.first() else {
                    return RevealEvaluation::Waiting;
                };
                let union = bounds_list
                    .iter()
                    .copied()
                    .fold(first, |acc, b| acc.union(&b));
                let target = if viewport_height.is_some_and(|vh| union.size.height > vh) {
                    first
                } else {
                    union
                };
                return RevealEvaluation::Ready(candidate.block_id, target);
            }
            CandidateState::Hidden => continue,
        }
    }

    if let Some((cell_block_id, _)) = pending.first_cell {
        match pending.first_cell_bounds {
            Some(bounds) => RevealEvaluation::Ready(cell_block_id, bounds),
            None => RevealEvaluation::NeedsBlockLayout(cell_block_id),
        }
    } else {
        match pending.table_bounds {
            Some(bounds) => RevealEvaluation::Ready(
                pending.first_table_id,
                Bounds {
                    origin: bounds.origin,
                    size: size(
                        bounds.size.width,
                        bounds.size.height.min(line_height.max(px(1.))),
                    ),
                },
            ),
            None => RevealEvaluation::NeedsBlockLayout(pending.first_table_id),
        }
    }
}

/// Advance to the next unresolved table block in document order. Discards any
/// cached window-space bounds (while retaining `Hidden` classifications) so
/// the newly active block is always measured fresh in the current viewport,
/// scrolling it into view if it is currently offscreen.
fn ensure_block_visible_for_layout(
    editor: &mut Editor,
    ctx: LayoutCallbackContext,
    needed_block_id: CustomBlockId,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    let current_edit_epoch = current_edit_epoch(editor, cx);
    let (switched_block, allow_scroll) = {
        let Some(addon) = editor.addon_mut::<LivePreviewAddon>() else {
            return;
        };
        let state = &mut addon.table_search;
        let Some(validation) = validate_layout_callback(state, current_edit_epoch, ctx) else {
            return;
        };
        if !validation.can_drive_reveal {
            return;
        }
        let Some(pending) = &mut state.pending_reveal else {
            return;
        };
        let switched = pending.active_block_id != needed_block_id;
        if switched {
            pending.active_block_id = needed_block_id;
            // Discard any stale window-space bounds while retaining Hidden classifications.
            pending.first_cell_bounds = None;
            pending.table_bounds = None;
            for candidate in &mut pending.candidates {
                if matches!(candidate.state, CandidateState::Visible(_)) {
                    candidate.state = CandidateState::Pending;
                }
            }
        }
        let allow_scroll = pending.scrolled_to_block != Some(needed_block_id);
        (switched, allow_scroll)
    };

    let scrolled = if allow_scroll {
        let did_scroll = editor.ensure_block_visible_for_layout(needed_block_id, window, cx);
        if did_scroll
            && let Some(addon) = editor.addon_mut::<LivePreviewAddon>()
            && let Some(pending) = &mut addon.table_search.pending_reveal
            && pending.activation_id == ctx.activation_id.unwrap_or_default()
        {
            pending.scrolled_to_block = Some(needed_block_id);
        }
        did_scroll
    } else {
        false
    };

    if !scrolled && switched_block {
        cx.notify();
    }
}

fn apply_table_reveal(
    editor: &mut Editor,
    ctx: LayoutCallbackContext,
    target_block_id: CustomBlockId,
    target_bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    let Some(block_row) = editor.row_for_block(target_block_id, cx) else {
        if let Some(addon) = editor.addon_mut::<LivePreviewAddon>()
            && addon
                .table_search
                .pending_reveal
                .as_ref()
                .is_some_and(|pending| pending.block_ids.contains(&target_block_id))
        {
            addon.table_search.pending_reveal = None;
        }
        return;
    };

    let current_edit_epoch = current_edit_epoch(editor, cx);
    let (scroll_handle, line_height, consumed_meta) = {
        let Some(addon) = editor.addon_mut::<LivePreviewAddon>() else {
            return;
        };
        let state = &mut addon.table_search;
        let Some(validation) = validate_layout_callback(state, current_edit_epoch, ctx) else {
            return;
        };
        if !validation.can_drive_reveal {
            return;
        }
        let Some(table) = state.mounted_tables.get(&target_block_id) else {
            state.pending_reveal = None;
            return;
        };
        let handle = table.scroll_handle.clone();
        let line_height = table.line_height.get();
        let use_mapped_highlights = !state.matches.is_empty();
        // Consume the request once, even if the target is already visible.
        let consumed = state.pending_reveal.take();
        #[cfg(test)]
        {
            state.last_revealed_block_id = Some(target_block_id);
            state.last_revealed_target_bounds = Some(target_bounds);
        }
        (
            handle,
            line_height,
            consumed.map(|p| (p, use_mapped_highlights)),
        )
    };

    if let Some(viewport) = editor.last_bounds().copied() {
        let center_on_match = EditorSettings::get_global(cx).search.center_on_match;
        let delta_px = if center_on_match {
            target_bounds.center().y - viewport.center().y
        } else if target_bounds.top() < viewport.top() {
            target_bounds.top() - viewport.top()
        } else if target_bounds.bottom() > viewport.bottom() {
            target_bounds.bottom() - viewport.bottom()
        } else {
            px(0.)
        };

        if delta_px.abs() > px(0.5) && line_height > px(0.) {
            let delta_rows = f32::from(delta_px) / f32::from(line_height);
            editor.apply_scroll_delta(point(0., delta_rows), window, cx);
        }
    }

    let h_viewport = scroll_handle.bounds();
    let max_offset_x = scroll_handle.max_offset().x;
    if h_viewport.size.width > px(0.) && max_offset_x > px(0.) {
        let current = scroll_handle.offset();
        let shift = if target_bounds.left() < h_viewport.left() {
            h_viewport.left() - target_bounds.left()
        } else if target_bounds.right() > h_viewport.right() {
            if target_bounds.size.width > h_viewport.size.width {
                h_viewport.left() - target_bounds.left()
            } else {
                h_viewport.right() - target_bounds.right()
            }
        } else {
            px(0.)
        };
        let new_x = (current.x + shift).clamp(-max_offset_x, Pixels::ZERO);
        if (new_x - current.x).abs() > px(0.5) {
            scroll_handle.set_offset(point(new_x, current.y));
            cx.notify();
        }
    }

    if let Some((consumed, use_mapped_highlights)) = consumed_meta {
        let post_scroll_y = editor.scroll_position(cx).y;
        let post_table_scroll_x = scroll_handle.offset().x;
        if let Some(addon) = editor.addon_mut::<LivePreviewAddon>()
            && addon.table_search.generation == consumed.generation
            && addon.table_search.pending_reveal.is_none()
        {
            let rearm_count = addon
                .table_search
                .recent_reveal
                .as_ref()
                .filter(|r| {
                    r.generation == consumed.generation && r.activation_id == consumed.activation_id
                })
                .map_or(0, |r| r.rearm_count);
            addon.table_search.recent_reveal = Some(RecentTableReveal {
                generation: consumed.generation,
                activation_id: consumed.activation_id,
                edit_epoch: current_edit_epoch,
                global_match_index: consumed.global_match_index,
                anchor_range: consumed.anchor_range,
                use_mapped_highlights,
                block_id: target_block_id,
                block_row: block_row.0,
                scroll_y: post_scroll_y,
                table_scroll_x: post_table_scroll_x,
                rearm_count,
            });
        }
    }
}

/// Thin element wrapper that reports its window-space bounds after prepaint.
pub(crate) struct ReportBounds {
    child: AnyElement,
    on_prepaint: Rc<dyn Fn(Bounds<Pixels>, &mut Window, &mut App)>,
}

impl ReportBounds {
    pub(crate) fn new(
        child: AnyElement,
        on_prepaint: impl Fn(Bounds<Pixels>, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            child,
            on_prepaint: Rc::new(on_prepaint),
        }
    }
}

impl Element for ReportBounds {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.child.prepaint(window, cx);
        (self.on_prepaint)(bounds, window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

pub(crate) fn is_sentinel_cell(range: &Range<Anchor>) -> bool {
    range.start == Anchor::Min && range.end == Anchor::Min
}

pub(crate) fn subscribe_table_parse_notifications(
    block_id: CustomBlockId,
    cells: &[MountedTableCell],
    cx: &mut Context<Editor>,
) -> Vec<Subscription> {
    let mut subscriptions = Vec::new();
    for cell in cells {
        let cell_position = cell.position;
        for piece in &cell.pieces {
            let piece_index = piece.piece_index;
            subscriptions.push(cx.observe(&piece.markdown, move |editor, _, cx| {
                if let Some(addon) = editor.addon_mut::<LivePreviewAddon>() {
                    addon
                        .table_search
                        .on_piece_parsed(block_id, cell_position, piece_index, cx);
                }
            }));
        }
    }
    subscriptions
}

#[cfg(test)]
impl TableSearchState {
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    pub(crate) fn mounted_table_ids_in_order(
        &self,
        snapshot: &MultiBufferSnapshot,
    ) -> Vec<CustomBlockId> {
        let mut tables: Vec<_> = self
            .mounted_tables
            .iter()
            .map(|(&id, table)| (table.table_range.start.to_offset(snapshot).0, id))
            .collect();
        tables.sort_by_key(|&(start, id)| (start, id.0));
        tables.into_iter().map(|(_, id)| id).collect()
    }

    pub(crate) fn mounted_table_ids(&self) -> Vec<CustomBlockId> {
        let mut ids: Vec<_> = self.mounted_tables.keys().copied().collect();
        ids.sort_by_key(|id| id.0);
        ids
    }

    pub(crate) fn cell_markdowns(
        &self,
        block_id: CustomBlockId,
        position: TableCellPosition,
    ) -> Vec<Entity<Markdown>> {
        self.mounted_tables
            .get(&block_id)
            .and_then(|table| table.cell(position))
            .map(|cell| {
                cell.pieces
                    .iter()
                    .map(|piece| piece.markdown.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(crate) fn has_pending_reveal(&self) -> bool {
        self.pending_reveal.is_some()
    }

    pub(crate) fn pending_reveal_activation_id(&self) -> Option<u64> {
        self.pending_reveal.as_ref().map(|p| p.activation_id)
    }

    pub(crate) fn table_scroll_offset(
        &self,
        block_id: CustomBlockId,
    ) -> Option<gpui::Point<Pixels>> {
        self.mounted_tables
            .get(&block_id)
            .map(|table| table.scroll_handle.offset())
    }

    pub(crate) fn last_revealed_block_id(&self) -> Option<CustomBlockId> {
        self.last_revealed_block_id
    }

    pub(crate) fn last_revealed_target_bounds(&self) -> Option<Bounds<Pixels>> {
        self.last_revealed_target_bounds
    }
}
