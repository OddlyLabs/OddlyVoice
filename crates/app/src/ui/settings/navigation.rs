#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Space {
    Workbench,
    Engines,
    History,
}

impl Space {
    fn default_page(self) -> Page {
        match self {
            Self::Workbench => Page::Draft,
            Self::Engines => Page::InstalledPlugins,
            Self::History => Page::History,
        }
    }

    pub(super) fn slot_index(self) -> f32 {
        match self {
            Self::Workbench => 0.0,
            Self::Engines => 1.0,
            Self::History => 2.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Page {
    Draft,
    InstalledPlugins,
    AddPlugins,
    Compare,
    History,
    General,
    Appearance,
    Audio,
    Keys,
    Intelligence,
    Vocabulary,
    About,
    Help,
    CandidateOverlay,
}

use Page::*;

pub(super) const PLUGIN_PAGES: [(&str, Page); 4] = [
    ("eng-installed", InstalledPlugins),
    ("eng-add", AddPlugins),
    ("eng-compare", Compare),
    ("eng-overlay", CandidateOverlay),
];

pub(super) const SETTINGS_GROUPS: [(&str, &[(&str, Page)]); 3] = [
    (
        "应用",
        &[
            ("settings-general", General),
            ("settings-appearance", Appearance),
        ],
    ),
    (
        "听写偏好",
        &[
            ("settings-intelligence", Intelligence),
            ("settings-vocabulary", Vocabulary),
            ("settings-audio", Audio),
            ("settings-keys", Keys),
        ],
    ),
    (
        "支持",
        &[("settings-about", About), ("settings-help", Help)],
    ),
];

impl Page {
    pub(super) fn info(self) -> (&'static str, &'static str) {
        match self {
            Draft => ("microphone", "语音听写"),
            InstalledPlugins => ("puzzle", "已安装插件"),
            AddPlugins => ("plus", "添加插件"),
            Compare => ("chart-bar", "渠道对比"),
            History => ("history", "历史记录"),
            General => ("settings", "通用设置"),
            Appearance => ("palette", "外观与主题"),
            Audio => ("volume", "麦克风与声音"),
            Keys => ("keyboard", "快捷键"),
            Intelligence => ("sparkles", "智能定稿"),
            Vocabulary => ("file-text", "个人词库"),
            About => ("info-circle", "版本与更新"),
            Help => ("help-circle", "使用帮助"),
            CandidateOverlay => ("window-maximize", "候选浮窗"),
        }
    }

    pub(super) fn space(self) -> Option<Space> {
        match self {
            Draft => Some(Space::Workbench),
            InstalledPlugins | AddPlugins | Compare | CandidateOverlay => Some(Space::Engines),
            History => Some(Space::History),
            General | Appearance | Intelligence | Vocabulary | Audio | Keys | About | Help => None,
        }
    }
}

const HISTORY_LIMIT: usize = 64;

pub(super) struct Navigation {
    page: Page,
    last_plugin_page: Page,
    last_app_page: Page,
    last_settings_page: Page,
    back: Vec<Page>,
    forward: Vec<Page>,
}

impl Default for Navigation {
    fn default() -> Self {
        Self {
            page: Draft,
            last_plugin_page: InstalledPlugins,
            last_app_page: Draft,
            last_settings_page: General,
            back: Vec::new(),
            forward: Vec::new(),
        }
    }
}

impl Navigation {
    pub(super) fn page(&self) -> Page {
        self.page
    }

    pub(super) fn space_page(&self, space: Space) -> Page {
        if self.page.space() == Some(space) {
            self.page
        } else if space == Space::Engines {
            self.last_plugin_page
        } else {
            space.default_page()
        }
    }

    pub(super) fn settings_page(&self) -> Page {
        self.last_settings_page
    }

    pub(super) fn settings_return_page(&self) -> Page {
        self.back
            .iter()
            .rev()
            .find(|page| page.space().is_some())
            .copied()
            .unwrap_or(self.last_app_page)
    }

    pub(super) fn history_page(&self, forward: bool) -> Option<Page> {
        let history = if forward { &self.forward } else { &self.back };
        history.last().copied()
    }

    pub(super) fn visit(&mut self, page: Page) -> Option<Page> {
        if self.page == page {
            return None;
        }
        Self::push(&mut self.back, self.page);
        self.forward.clear();
        Some(self.set_page(page))
    }

    pub(super) fn step(&mut self, forward: bool) -> Option<Page> {
        let (from, to) = if forward {
            (&mut self.forward, &mut self.back)
        } else {
            (&mut self.back, &mut self.forward)
        };
        let next = from.pop()?;
        Self::push(to, self.page);
        Some(self.set_page(next))
    }

    pub(super) fn close_settings(&mut self) -> Option<Page> {
        if self.page.space().is_some() {
            return None;
        }
        let target = self.settings_return_page();
        if let Some(entry) = self.back.iter().rposition(|page| page.space().is_some()) {
            self.back.truncate(entry);
        } else {
            self.back.clear();
        }
        self.forward.clear();
        Some(self.set_page(target))
    }

    fn set_page(&mut self, page: Page) -> Page {
        let previous = std::mem::replace(&mut self.page, page);
        match page.space() {
            Some(space) => {
                self.last_app_page = page;
                if space == Space::Engines {
                    self.last_plugin_page = page;
                }
            }
            None => self.last_settings_page = page,
        }
        previous
    }

    fn push(history: &mut Vec<Page>, page: Page) {
        if history.len() == HISTORY_LIMIT {
            history.remove(0);
        }
        history.push(page);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_space_opens_installed_and_remembers_its_subpage() {
        let mut nav = Navigation::default();
        assert_eq!(nav.space_page(Space::Engines), InstalledPlugins);
        for page in [InstalledPlugins, AddPlugins, Compare, CandidateOverlay] {
            assert_eq!(page.space(), Some(Space::Engines));
            nav.visit(page);
            assert_eq!(nav.space_page(Space::Engines), page);
        }
        nav.visit(History);
        assert_eq!(nav.space_page(Space::Engines), CandidateOverlay);
    }

    #[test]
    fn closing_settings_restores_plugin_page_without_reopening_settings_on_back() {
        let mut nav = Navigation::default();
        for page in [InstalledPlugins, AddPlugins, General, Audio] {
            nav.visit(page);
        }
        assert_eq!(nav.settings_return_page(), AddPlugins);
        assert_eq!(nav.close_settings(), Some(Audio));
        assert_eq!(nav.page(), AddPlugins);
        assert_eq!(nav.settings_page(), Audio);
        nav.step(false);
        assert_eq!(nav.page(), InstalledPlugins);
        nav.step(true);
        assert_eq!(nav.page(), AddPlugins);
        assert_eq!(nav.history_page(true), None);
    }

    #[test]
    fn repeated_visit_preserves_forward_history_and_new_visit_clears_it() {
        let mut nav = Navigation::default();
        nav.visit(InstalledPlugins);
        nav.visit(Compare);
        nav.step(false);
        assert_eq!(nav.visit(InstalledPlugins), None);
        assert_eq!(nav.history_page(true), Some(Compare));
        nav.visit(History);
        assert_eq!(nav.history_page(true), None);
    }
}
