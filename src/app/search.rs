use super::*;

impl EngawaApp {
    pub(super) fn start_search(&mut self, panel: PanelId, pattern: String) {
        let options = self
            .workspace
            .panel(panel)
            .and_then(|p| match &p.content {
                PanelContent::Search(s) if s.mode == SearchMode::Name => Some(s.options),
                _ => None,
            })
            .unwrap_or_else(SearchOptions::name_default);
        if let Err(err) = self.start_search_with_options(panel, pattern, options) {
            self.set_error(err);
        }
    }

    pub(super) fn start_search_with_options(
        &mut self,
        panel: PanelId,
        pattern: String,
        options: SearchOptions,
    ) -> Result<(), String> {
        let Some(root) = self.workspace.panel(panel).and_then(|p| match &p.content {
            PanelContent::Search(s) => Some(s.root.clone()),
            _ => None,
        }) else {
            return Err("search panel no longer exists".into());
        };
        // Cancel a previous search task attached to this panel if still active.
        let previous_task = self.workspace.panel(panel).and_then(|p| match &p.content {
            PanelContent::Search(s) => s.task_id,
            _ => None,
        });
        if let Some(id) = previous_task
            && self.tasks.get(id).is_some_and(|t| t.status.active())
        {
            self.tasks.cancel(id);
        }
        let shared = Arc::new(Mutex::new(Vec::<SearchHit>::new()));
        match self
            .tasks
            .spawn_search(root.clone(), pattern.clone(), options, Arc::clone(&shared))
        {
            Ok(task_id) => {
                if let Some(p) = self.workspace.panel_mut(panel)
                    && let PanelContent::Search(s) = &mut p.content
                {
                    s.root = root;
                    s.pattern = pattern.clone();
                    s.mode = SearchMode::Name;
                    s.options = options;
                    s.attach_task(task_id, shared);
                }
                self.set_status(format!("Searching names for \"{pattern}\"..."));
                self.workspace.update_task_panels(&self.tasks.snapshot());
                Ok(())
            }
            Err(err) => {
                if let Some(p) = self.workspace.panel_mut(panel)
                    && let PanelContent::Search(s) = &mut p.content
                {
                    s.root = root;
                    s.pattern = pattern;
                    s.mode = SearchMode::Name;
                    s.options = options;
                    s.task_id = None;
                    s.shared_results = None;
                    s.results.clear();
                    s.hits.clear();
                    s.cursor = None;
                    s.cursor_hit = None;
                    s.error = Some(err.clone());
                    s.done = true;
                    s.rebuild();
                }
                Err(err)
            }
        }
    }

    pub(super) fn start_content_search(&mut self, panel: PanelId, pattern: String) {
        if pattern.trim().is_empty() {
            self.set_error("content pattern cannot be empty");
            return;
        }
        let options = self
            .workspace
            .panel(panel)
            .and_then(|p| match &p.content {
                PanelContent::Search(s) if s.mode == SearchMode::Content => Some(s.options),
                _ => None,
            })
            .unwrap_or_else(SearchOptions::content_default);
        if let Err(err) = self.start_content_search_with_options(panel, pattern, options) {
            self.set_error(err);
        }
    }

    pub(super) fn start_content_search_with_options(
        &mut self,
        panel: PanelId,
        pattern: String,
        options: SearchOptions,
    ) -> Result<(), String> {
        if pattern.trim().is_empty() {
            return Err("content pattern cannot be empty".into());
        }
        let Some(root) = self.workspace.panel(panel).and_then(|p| match &p.content {
            PanelContent::Search(s) => Some(s.root.clone()),
            _ => None,
        }) else {
            return Err("search panel no longer exists".into());
        };
        let previous_task = self.workspace.panel(panel).and_then(|p| match &p.content {
            PanelContent::Search(s) => s.task_id,
            _ => None,
        });
        if let Some(id) = previous_task
            && self.tasks.get(id).is_some_and(|t| t.status.active())
        {
            self.tasks.cancel(id);
        }
        let shared = Arc::new(Mutex::new(Vec::<SearchHit>::new()));
        match self.tasks.spawn_content_search(
            root.clone(),
            pattern.clone(),
            options,
            Arc::clone(&shared),
        ) {
            Ok(task_id) => {
                if let Some(p) = self.workspace.panel_mut(panel)
                    && let PanelContent::Search(s) = &mut p.content
                {
                    s.root = root;
                    s.pattern = pattern.clone();
                    s.mode = SearchMode::Content;
                    s.options = options;
                    s.attach_task(task_id, shared);
                }
                self.set_status(format!("Searching contents for \"{pattern}\"..."));
                self.workspace.update_task_panels(&self.tasks.snapshot());
                Ok(())
            }
            Err(err) => {
                if let Some(p) = self.workspace.panel_mut(panel)
                    && let PanelContent::Search(s) = &mut p.content
                {
                    s.root = root;
                    s.pattern = pattern;
                    s.mode = SearchMode::Content;
                    s.options = options;
                    s.task_id = None;
                    s.shared_results = None;
                    s.results.clear();
                    s.hits.clear();
                    s.cursor = None;
                    s.cursor_hit = None;
                    s.error = Some(err.clone());
                    s.done = true;
                    s.rebuild();
                }
                Err(err)
            }
        }
    }

    pub(super) fn search_panel_for_action(
        &self,
        context: &InvocationContext,
    ) -> Result<PanelId, String> {
        if let Some(pid) = Self::context_panel_id(context) {
            return match self.workspace.panel(pid) {
                Some(panel) if matches!(panel.content, PanelContent::Search(_)) => Ok(pid),
                Some(_) => Err("command requires a search panel context".into()),
                None => Err("context panel no longer exists".into()),
            };
        }
        if matches!(context, InvocationContext::Global)
            && let Some(pid) = self.workspace.focus_panel
            && self
                .workspace
                .panel(pid)
                .is_some_and(|panel| matches!(panel.content, PanelContent::Search(_)))
        {
            return Ok(pid);
        }
        Err("command requires a search panel context".into())
    }

    pub(super) fn toggle_search_option(
        &mut self,
        context: &InvocationContext,
        case_sensitive: bool,
    ) -> Result<(), String> {
        let pid = self.search_panel_for_action(context)?;
        let (mode, pattern, mut options) = {
            let Some(panel) = self.workspace.panel(pid) else {
                return Err("search panel no longer exists".into());
            };
            let PanelContent::Search(search) = &panel.content else {
                return Err("command requires a search panel context".into());
            };
            (search.mode, search.pattern.clone(), search.options)
        };
        if case_sensitive {
            options.case_sensitive = !options.case_sensitive;
        } else {
            options.use_regex = !options.use_regex;
        }
        if let Some(panel) = self.workspace.panel_mut(pid)
            && let PanelContent::Search(search) = &mut panel.content
        {
            search.options = options;
            search.rebuild();
        }
        if pattern.trim().is_empty() {
            self.set_status(format!(
                "Search options: {} (no active pattern)",
                options.describe()
            ));
            return Ok(());
        }
        let result = match mode {
            SearchMode::Name => self.start_search_with_options(pid, pattern, options),
            SearchMode::Content => self.start_content_search_with_options(pid, pattern, options),
        };
        match result {
            Ok(()) => {
                self.set_status(format!("Search options: {}", options.describe()));
                Ok(())
            }
            Err(err) => Err(err),
        }
    }
}
