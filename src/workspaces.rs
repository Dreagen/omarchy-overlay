//! Omarchy Overlay's own workspaces. Windows has no documented way to move another app's window
//! between its virtual desktops, so the windows of a workspace that is not shown are parked off
//! the left edge of the screen. Each one is in the placement journal before it moves, so exit and
//! crash recovery bring every window back.
use super::*;
use crate::workspace_owner;
pub(super) struct Parked {
    workspace: usize,
    /// Where the window was when it was parked.
    rect: RECT,
    /// The journal entry was made for parking, not by tiling, and goes when the window returns.
    fresh: bool,
}
/// Every top-level window, top of the z-order first.
pub(super) unsafe fn top_windows() -> Vec<isize> {
    let mut found: Vec<isize> = vec![];
    unsafe extern "system" fn enumerate(hwnd: HWND, parameter: LPARAM) -> i32 {
        (*(parameter as *mut Vec<isize>)).push(hwnd as isize);
        1
    }
    EnumWindows(Some(enumerate), &mut found as *mut _ as isize);
    found
}
const MOVE: u32 = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
/// The monitor a parked window came from.
unsafe fn parked_monitor(parked: &Parked) -> isize {
    MonitorFromRect(&parked.rect, MONITOR_DEFAULTTONEAREST) as isize
}
/// The work area `[left, top, right, bottom]` of a monitor.
unsafe fn work_of(monitor: isize) -> Option<[i32; 4]> {
    settings::displays()
        .into_iter()
        .find(|display| display.monitor as isize == monitor)
        .map(|display| [display.work.x, display.work.y, display.work.x + display.work.w, display.work.y + display.work.h])
}
/// The connected monitors, left to right.
unsafe fn monitors_left_to_right() -> Vec<isize> {
    let mut displays = settings::displays();
    displays.sort_by_key(|display| (display.work.x, display.work.y));
    displays.into_iter().map(|display| display.monitor as isize).collect()
}
/// Where a monitor remembers the window to focus on a workspace.
fn focus_slot(per_monitor: bool, monitor: isize, workspace: usize) -> usize {
    if per_monitor {
        (monitor as usize) << 4 | workspace
    } else {
        workspace
    }
}
fn handoff_path(directory: &Path) -> PathBuf {
    directory.join("workspace-handoff.json")
}
impl App {
    /// Parks one window for `workspace`. False when the window is not one the overlay may move.
    unsafe fn park(&mut self, hwnd: HWND, workspace: usize) -> bool {
        let key = hwnd as isize;
        // A window the scrolling layout minimized stays minimized and returns with its workspace.
        let minimized = scrolling_runtime::current_hidden(hwnd);
        if self.parked.contains_key(&key)
            || window_actions::popped(hwnd)
            || !(minimized || self.full_screen.contains_key(&key) || self.movable(hwnd))
        {
            return false;
        }
        let fresh = !self.saved.get(&key).is_some_and(|saved| saved.matches(hwnd));
        let mut rect: RECT = zeroed();
        if GetWindowRect(hwnd, &mut rect) == 0 || !self.snapshot(hwnd) {
            return false;
        }
        self.parked.insert(key, Parked { workspace, rect, fresh });
        if !minimized {
            let x = GetSystemMetrics(SM_XVIRTUALSCREEN) - (rect.right - rect.left) - 64;
            SetWindowPos(hwnd, null_mut(), x, rect.top, 0, 0, MOVE | SWP_ASYNCWINDOWPOS);
        }
        true
    }
    unsafe fn unpark(&mut self, key: isize) {
        self.unpark_to(key, None);
    }
    /// Brings a parked window back, onto `monitor` when it was parked from another one.
    unsafe fn unpark_to(&mut self, key: isize, monitor: Option<isize>) {
        let Some(parked) = self.parked.remove(&key) else {
            return;
        };
        let hwnd = key as HWND;
        if IsWindow(hwnd) == 0 {
            return;
        }
        if IsIconic(hwnd) == 0 {
            let (mut left, mut top) = (parked.rect.left, parked.rect.top);
            let from = parked_monitor(&parked);
            if let Some((source, target)) = monitor.filter(|&m| m != from).and_then(|m| Some((work_of(from)?, work_of(m)?))) {
                let rect = [parked.rect.left, parked.rect.top, parked.rect.right, parked.rect.bottom];
                [left, top, ..] = workspace_owner::translate(rect, source, target);
            }
            // Synchronous where possible: the tiling pass that follows reads the window's monitor.
            let wait = if responsive(hwnd) { 0 } else { SWP_ASYNCWINDOWPOS };
            SetWindowPos(hwnd, null_mut(), left, top, 0, 0, MOVE | wait);
        }
        if parked.fresh && self.saved.remove(&key).is_some() {
            RemovePropW(hwnd, wide(PLACEMENT_OWNER).as_ptr());
            if let Err(error) = self.save_positions() {
                log(&error);
            }
        }
    }
    fn report_occupied(&mut self) {
        self.parked.retain(|&key, _| unsafe { IsWindow(key as HWND) } != 0);
        // With exclusive workspaces a number names one workspace, whichever monitor it is on.
        let per_monitor = self.config.per_monitor_workspaces && !self.config.exclusive();
        let focus = self.focus_monitor;
        let occupied = self
            .parked
            .values()
            .filter(|p| !per_monitor || unsafe { parked_monitor(p) } == focus)
            .fold(0u16, |mask, p| mask | 1 << p.workspace);
        crate::desktops::set_occupied(occupied);
    }
    /// The monitor a window is on, or for a parked one the monitor it was parked from;
    /// the monitor under the pointer when the desktop or nothing is in front.
    unsafe fn focus_monitor_now(&self) -> isize {
        let front = GetForegroundWindow();
        if let Some(parked) = self.parked.get(&(front as isize)) {
            return parked_monitor(parked);
        }
        let mut pid = 0;
        GetWindowThreadProcessId(front, &mut pid);
        if front.is_null()
            || pid == GetCurrentProcessId()
            || ["Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd"].contains(&window_class(front).as_str())
        {
            let mut point: POINT = zeroed();
            GetCursorPos(&mut point);
            return MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) as isize;
        }
        MonitorFromWindow(front, MONITOR_DEFAULTTONEAREST) as isize
    }
    /// Exclusive workspaces: the home of every hidden workspace that holds windows, the
    /// monitor they were parked from (the lowest handle if they came from several).
    unsafe fn hidden_homes(&self) -> HashMap<usize, isize> {
        let mut homes: HashMap<usize, isize> = HashMap::new();
        for parked in self.parked.values() {
            let monitor = parked_monitor(parked);
            homes.entry(parked.workspace).and_modify(|home| *home = (*home).min(monitor)).or_insert(monitor);
        }
        homes
    }
    /// Exclusive workspaces: who `workspace` is for when `monitor` asks for it.
    unsafe fn owner_of(&self, monitor: isize, workspace: usize) -> workspace_owner::Outcome {
        workspace_owner::resolve(&self.monitor_workspace, &self.hidden_homes(), monitor, workspace)
    }
    /// Exclusive workspaces: the pointer goes to the middle of the monitor's work area, so
    /// an empty monitor can be the focused one.
    unsafe fn point_at(&self, monitor: isize) {
        if let Some([left, top, right, bottom]) = work_of(monitor) {
            SetCursorPos((left + right) / 2, (top + bottom) / 2);
        }
    }
    /// Exclusive workspaces: focuses what `monitor` shows (the window last used there, else
    /// its top window, else the desktop) after the pointer went there.
    unsafe fn focus_shown_on(&mut self, monitor: isize, workspace: usize) {
        let remembered = self
            .workspace_focus
            .get(&focus_slot(true, monitor, workspace))
            .copied()
            .filter(|&key| IsWindow(key as HWND) != 0 && !self.parked.contains_key(&key));
        let target = remembered.or_else(|| self.shown_on(monitor as HMONITOR).first().map(|&hwnd| hwnd as isize));
        self.focus_or_desktop(target);
    }
    /// The workspace a monitor shows: its own with per-monitor workspaces, else the one
    /// every monitor shows.
    pub(super) fn workspace_of(&self, monitor: isize) -> usize {
        if self.config.per_monitor_workspaces {
            self.monitor_workspace.get(&monitor).copied().unwrap_or(self.workspace)
        } else {
            self.workspace
        }
    }
    /// A workspace button on a bar: that monitor switches (per-monitor workspaces), or
    /// every monitor does.
    pub(super) unsafe fn workspace_clicked(&mut self, workspace: usize, monitor: isize) {
        if self.config.per_monitor_workspaces {
            self.monitor_request = Some((monitor, workspace));
            self.follow_request = false;
            self.tick();
        } else if crate::desktops::select(workspace) {
            self.tick();
        }
        bar::poll();
    }
    /// Per-monitor workspaces turned on or off: every window comes back, every monitor
    /// starts on the workspace shown now.
    pub(super) unsafe fn reset_workspaces(&mut self) {
        let keys: Vec<isize> = self.parked.keys().copied().collect();
        for key in keys {
            self.unpark(key);
        }
        self.monitor_workspace.clear();
        self.focus_monitor = 0;
        self.monitor_request = None;
        self.follow_request = false;
        self.report_occupied();
        bar::set_monitor_workspaces(HashMap::new());
        self.dirty = true;
    }
    pub(super) unsafe fn focus_or_desktop(&mut self, target: Option<isize>) {
        // Seen first, so a refused focus change cannot read as the user picking a parked window.
        let front = GetForegroundWindow();
        self.seen_foreground = front as isize;
        let target = target.map_or(GetShellWindow(), |key| key as HWND);
        if SetForegroundWindow(target) != 0 && GetForegroundWindow() == target {
            return;
        }
        // Outside a key press Windows refuses; joining the front window's input is the
        // documented way to hand focus over (as overlay::bring_to_front does).
        let theirs = GetWindowThreadProcessId(front, null_mut());
        let ours = GetCurrentThreadId();
        if theirs != 0 && theirs != ours && AttachThreadInput(ours, theirs, 1) != 0 {
            SetForegroundWindow(target);
            AttachThreadInput(ours, theirs, 0);
        }
    }
    /// Called at the start of every tiling pass: follows a parked window the user activated
    /// (Alt+Tab, the taskbar) to its workspace, then parks and returns windows after a switch.
    pub(super) unsafe fn sync_workspace(&mut self) {
        let foreground = GetForegroundWindow() as isize;
        if foreground != self.seen_foreground {
            let before = std::mem::replace(&mut self.seen_foreground, foreground) as HWND;
            if let Some(workspace) = self.parked.get(&foreground).map(|p| p.workspace) {
                // Windows hands focus to the next window when one closes or minimizes. Only a
                // window the user chose, with the one before still there, changes workspace.
                if IsWindow(before) != 0 && IsWindowVisible(before) != 0 && IsIconic(before) == 0 {
                    crate::desktops::select(workspace);
                    self.workspace_focus.insert(workspace, foreground);
                } else {
                    let next = self.order.iter().copied().find(|&key| IsWindow(key as HWND) != 0);
                    self.focus_or_desktop(next);
                }
            }
        }
        let mut next = crate::desktops::current();
        // Per-monitor workspaces (Omarchy's model): only the monitor in use switches, and
        // moving to another monitor shows its workspace without switching anything.
        let per_monitor = self.config.per_monitor_workspaces;
        let exclusive = self.config.exclusive();
        if exclusive {
            // A monitor owns the number it shows: forget unplugged ones, and give new ones
            // a number no other monitor shows or holds windows in.
            let live = monitors_left_to_right();
            workspace_owner::prune(&mut self.monitor_workspace, &live);
            let reserved: Vec<usize> = self.hidden_homes().into_keys().collect();
            let focus = self.focus_monitor_now();
            workspace_owner::seed(&mut self.monitor_workspace, &live, focus, self.workspace, &reserved, crate::desktops::LIMIT);
        } else if per_monitor {
            // Every monitor starts out showing the workspace shown now, so one that was
            // never focused keeps its own number when another switches.
            for display in settings::displays() {
                self.monitor_workspace.entry(display.monitor as isize).or_insert(self.workspace);
            }
        }
        let request = self.monitor_request.take().filter(|_| per_monitor);
        let follow = std::mem::take(&mut self.follow_request) && per_monitor;
        let mut monitor = if per_monitor { self.focus_monitor_now() } else { 0 };
        // The monitor focus moves to, with exclusive workspaces, when another one has the number.
        let mut jump = None;
        if let Some((mut asked, workspace)) = request {
            if follow {
                jump = Some(asked);
            }
            if exclusive {
                if let workspace_owner::Outcome::GoTo(home) = self.owner_of(asked, workspace) {
                    asked = home;
                    jump = Some(home);
                }
            }
            // A bar button: that bar's monitor switches, whichever monitor has focus.
            monitor = asked;
            self.focus_monitor = asked;
            self.workspace = self.workspace_of(asked);
            next = workspace;
            crate::desktops::select_quiet(workspace);
        }
        if per_monitor && request.is_none() && monitor != self.focus_monitor {
            self.focus_monitor = monitor;
            let shown = if exclusive {
                self.workspace_of(monitor)
            } else {
                *self.monitor_workspace.entry(monitor).or_insert(self.workspace)
            };
            let requested = next != self.workspace;
            self.workspace = shown;
            if !requested || next == shown {
                crate::desktops::select_quiet(shown);
                self.report_occupied();
                return;
            }
        }
        if exclusive && request.is_none() && next != self.workspace {
            if let workspace_owner::Outcome::GoTo(home) = self.owner_of(monitor, next) {
                monitor = home;
                jump = Some(home);
                self.focus_monitor = home;
                self.workspace = self.workspace_of(home);
            }
        }
        if let Some(home) = jump {
            self.point_at(home);
        }
        if next == self.workspace {
            if let Some(home) = jump {
                self.focus_shown_on(home, next);
                self.report_occupied();
            }
            return;
        }
        let old = std::mem::replace(&mut self.workspace, next);
        if per_monitor {
            self.monitor_workspace.insert(monitor, next);
        }
        // Focus is remembered per workspace, and per monitor when monitors switch alone.
        let slot = |workspace: usize| focus_slot(per_monitor, monitor, workspace);
        if !self.parked.contains_key(&foreground) {
            self.workspace_focus.insert(slot(old), foreground);
        }
        let on_monitor = |key: isize| !per_monitor || MonitorFromWindow(key as HWND, MONITOR_DEFAULTTONEAREST) as isize == monitor;
        let found = top_windows();
        for &key in &found {
            if on_monitor(key) {
                self.park(key as HWND, old);
            }
        }
        // EnumWindows runs top to bottom, so the first window back is the one that was on top.
        // With exclusive workspaces the number has one home, so every window parked for it
        // comes back, onto this monitor if it was parked from another.
        let back: Vec<isize> = found
            .iter()
            .copied()
            .filter(|key| {
                self.parked
                    .get(key)
                    .is_some_and(|p| p.workspace == next && (!per_monitor || exclusive || parked_monitor(p) == monitor))
            })
            .collect();
        for &key in &back {
            self.unpark_to(key, exclusive.then_some(monitor));
        }
        self.show_returned_groups(&back);
        let target = self
            .workspace_focus
            .get(&slot(next))
            .copied()
            .filter(|key| back.contains(key))
            .or(back.iter().copied().find(|&key| IsIconic(key as HWND) == 0));
        self.focus_or_desktop(target);
        self.report_occupied();
        self.share_monitor_workspaces();
    }
    /// Tells the bar what each monitor shows, so each monitor's bar shows its own.
    pub(super) unsafe fn share_monitor_workspaces(&self) {
        bar::set_monitor_workspaces(if self.config.per_monitor_workspaces {
            self.monitor_workspace.clone()
        } else {
            HashMap::new()
        });
    }
    /// Omarchy's Super+Shift+number: sends the focused window to a workspace and, unless
    /// `silent`, goes there with it.
    pub(super) unsafe fn move_to_workspace(&mut self, workspace: usize, silent: bool) {
        let hwnd = GetForegroundWindow();
        if self.config.exclusive() {
            self.move_to_owned_workspace(hwnd, workspace, silent);
            return;
        }
        if !self.active || workspace == self.workspace || !self.park(hwnd, workspace) {
            return;
        }
        let key = hwnd as isize;
        // The group's hidden windows go with the one shown.
        let members: Vec<isize> =
            self.groups.iter().filter(|g| g.members.contains(&key)).flat_map(|g| g.members.clone()).collect();
        for member in members.into_iter().filter(|m| *m != key) {
            self.park(member as HWND, workspace);
        }
        self.order.retain(|other| *other != key);
        self.report_occupied();
        if silent {
            self.focus_or_desktop(self.order.first().copied());
        } else {
            self.workspace_focus.insert(workspace, key);
            crate::desktops::select(workspace);
        }
        self.dirty = true;
        self.tick();
        bar::poll();
    }
    /// Super+Shift+number with exclusive workspaces: the window goes to the monitor that
    /// has the workspace (its home) and, unless `silent`, focus goes there with it. A
    /// number nobody has is taken by the window's own monitor.
    unsafe fn move_to_owned_workspace(&mut self, hwnd: HWND, workspace: usize, silent: bool) {
        use workspace_owner::Outcome;
        let origin = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) as isize;
        let key = hwnd as isize;
        let outcome = self.owner_of(origin, workspace);
        if !self.active || outcome == Outcome::Here {
            return;
        }
        let home = match outcome {
            Outcome::GoTo(home) => home,
            _ => origin,
        };
        let shown_there = home != origin && self.monitor_workspace.get(&home) == Some(&workspace);
        if shown_there {
            // The workspace is on screen on its home monitor: the window goes straight there.
            let displays = settings::displays();
            let (Some(from), Some(to)) =
                (displays.iter().find(|d| d.monitor as isize == origin), displays.iter().find(|d| d.monitor as isize == home))
            else {
                return;
            };
            if !self.movable(hwnd) || !responsive(hwnd) || !self.move_to_display(hwnd, from.work, to) {
                return;
            }
        } else {
            if !self.park(hwnd, workspace) {
                return;
            }
            // The group's hidden windows go with the one shown.
            let members: Vec<isize> =
                self.groups.iter().filter(|g| g.members.contains(&key)).flat_map(|g| g.members.clone()).collect();
            for &member in members.iter().filter(|m| **m != key) {
                self.park(member as HWND, workspace);
            }
            if home != origin {
                // Parked from the home monitor, so the workspace brings it back there.
                if let (Some(from), Some(to)) = (work_of(origin), work_of(home)) {
                    for moved in self.parked.iter_mut().filter(|(k, _)| **k == key || members.contains(k)) {
                        let r = moved.1.rect;
                        let [left, top, right, bottom] = workspace_owner::translate([r.left, r.top, r.right, r.bottom], from, to);
                        moved.1.rect = RECT { left, top, right, bottom };
                    }
                }
            }
            self.order.retain(|other| *other != key);
        }
        self.report_occupied();
        if silent {
            let beside = self.shown_on(origin as HMONITOR).first().map(|&other| other as isize);
            self.focus_or_desktop(beside);
        } else {
            self.workspace_focus.insert(focus_slot(true, home, workspace), key);
            if home == origin {
                // A number nobody has: this monitor switches to it with the window.
                crate::desktops::select(workspace);
            } else {
                self.monitor_request = Some((home, workspace));
                self.follow_request = true;
            }
        }
        self.dirty = true;
        self.tick();
        bar::poll();
    }
    /// A shell-mode Restart: writes the workspaces for the new copy, so parked windows can
    /// stay parked. False when it could not, and they must go back on screen.
    pub(super) fn hand_off_workspaces(&self) -> bool {
        let parked = self.parked.iter().map(|(&window, p)| crate::bar_model::HandedPark {
            window,
            workspace: p.workspace,
            rect: [p.rect.left, p.rect.top, p.rect.right, p.rect.bottom],
            fresh: p.fresh,
        });
        let handoff = crate::bar_model::Handoff {
            workspace: self.workspace,
            monitors: self.monitor_workspace.iter().map(|(&m, &w)| (m, w)).collect(),
            parked: parked.collect(),
        };
        write_json_atomic(&handoff_path(&self.directory), &handoff).map_err(|e| log(&e)).is_ok()
    }
    /// After a shell-mode Restart (`keep`): takes over the old copy's workspaces and parked
    /// windows. Any other start only removes a hand-off left behind. A window the hand-off
    /// does not name is tiled on the shown workspace, so none stays off screen.
    pub(super) unsafe fn adopt_workspaces(&mut self, keep: bool) {
        let path = handoff_path(&self.directory);
        if !path.exists() {
            return;
        }
        let text = profile::read_text(&path);
        if let Err(error) = fs::remove_file(&path) {
            log(&error.to_string());
        }
        let Some(handoff) = text
            .ok()
            .filter(|_| keep)
            .and_then(|text| serde_json::from_str::<crate::bar_model::Handoff>(&text).map_err(|e| log(&e.to_string())).ok())
            .and_then(|handoff| handoff.usable(|window| self.saved.contains_key(&window), crate::desktops::LIMIT))
        else {
            return;
        };
        self.workspace = handoff.workspace;
        crate::desktops::select_quiet(handoff.workspace);
        self.monitor_workspace = handoff.monitors.into_iter().collect();
        if self.config.exclusive() {
            // Another copy may have run without the option: no two monitors keep one number.
            let live = monitors_left_to_right();
            workspace_owner::prune(&mut self.monitor_workspace, &live);
            let focus = self.focus_monitor_now();
            workspace_owner::dedupe(&mut self.monitor_workspace, focus, &live, crate::desktops::LIMIT);
        }
        for p in handoff.parked {
            let [left, top, right, bottom] = p.rect;
            let rect = RECT { left, top, right, bottom };
            self.parked.insert(p.window, Parked { workspace: p.workspace, rect, fresh: p.fresh });
        }
        self.report_occupied();
    }
    /// Tiling stopped: the journal has just put every window back.
    pub(super) fn forget_workspaces(&mut self) {
        self.parked.clear();
        self.workspace_focus.clear();
        self.monitor_workspace.clear();
        self.focus_monitor = 0;
        self.monitor_request = None;
        self.follow_request = false;
        crate::desktops::set_occupied(0);
    }
}
