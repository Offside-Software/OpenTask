import { BrowserRouter, Routes, Route, Navigate, useNavigate, useParams } from "react-router-dom";
import { AuthProvider } from "./auth/authContext";
import { useAuth } from "./auth/useAuth";
import { LoadingScreen } from "./components/ui/LoadingScreen";
import { LoginPage } from "./auth/LoginPage";
import { Sidebar } from "./components/layout/Sidebar";
import { DashboardPage } from "./pages/Dashboard";
import { WorkspacesPage } from "./pages/Workspaces";
import { ProjectDetailsPage } from "./pages/ProjectDetails";
import { NotificationsPage } from "./pages/Notifications";
import { TaskRedirectPage } from "./pages/TaskRedirectPage";
import { NotFoundPage } from "./pages/NotFound";
import { SettingsModal } from "./components/modals/SettingsModal";
import { TelegramLinkPrompt } from "./components/notifications/TelegramLinkPrompt";
import { useEffect, useState } from "react";
import { ThemeProvider } from "./context/themeContext";
import { isTauriEnvironment } from "./services/apiClient";
import { openExternalUrl } from "./utils/openExternal";
import { FeedbackModal } from "./components/modals/FeedbackModal";
import { MeetingUploadTray } from "./components/meetings/MeetingUploadTray";
import { ProjectTabsProvider, useProjectTabs } from "./context/projectTabsContext";
import { ToastProvider } from "./design-system/Toast";
import { UpdateProvider } from "./components/updater/UpdateChecker";
import { TitleBar } from "./components/layout/TitleBar";
import "./App.css";

function AppShell() {
  const { user, isLoading } = useAuth();
  const [isSettingsOpen, setIsSettingsOpen] = useState(false);
  const [isFeedbackOpen, setIsFeedbackOpen] = useState(false);

  useEffect(() => {
    if (!isTauriEnvironment()) return;

    const handleExternalLinkClick = (e: MouseEvent) => {
      if (e.defaultPrevented) return;
      const anchor = (e.target as HTMLElement | null)?.closest?.("a[href]") as HTMLAnchorElement | null;
      if (!anchor || anchor.hasAttribute("download")) return;

      const rawHref = anchor.getAttribute("href");
      if (!rawHref || rawHref.startsWith("#")) return;

      try {
        const resolved = new URL(anchor.href, window.location.href);
        if (resolved.protocol !== "http:" && resolved.protocol !== "https:") return;

        const isBlank = anchor.getAttribute("target") === "_blank";
        const isExternalOrigin = resolved.origin !== window.location.origin;
        if (isBlank || isExternalOrigin) {
          e.preventDefault();
          void openExternalUrl(resolved.href);
        }
      } catch {
        // Ignore malformed URLs
      }
    };

    document.addEventListener("click", handleExternalLinkClick);
    return () => document.removeEventListener("click", handleExternalLinkClick);
  }, []);

  return (
    <div className="h-screen w-full bg-background text-foreground flex flex-col overflow-hidden selection:bg-primary/20 transition-colors duration-150 relative">
      <TitleBar />

      <div className="flex-1 flex overflow-hidden relative min-h-0">
        {isLoading ? (
          <LoadingScreen message="Resolving session…" />
        ) : !user ? (
          <LoginPage />
        ) : (
          <>
            <Sidebar
              onOpenSettings={() => setIsSettingsOpen(true)}
              onOpenFeedback={() => setIsFeedbackOpen(true)}
            />

            <main className="flex-1 overflow-y-auto no-scrollbar bg-background flex flex-col min-w-0">
              <div className="px-4 pt-4 sm:pt-6 pb-6 flex-1 flex flex-col min-h-0">
                <Routes>
                  <Route path="/" element={<Navigate to="/dashboard" replace />} />
                  <Route path="/dashboard" element={<DashboardPage />} />
                  <Route path="/workspaces" element={<WorkspacesPage />} />
                  <Route path="/projects/:projectId" element={<ProjectDetailsPageWrapper />} />
                  <Route path="/tasks/:taskId" element={<TaskRedirectPage />} />
                  <Route path="/notifications" element={<NotificationsPage />} />
                  <Route path="*" element={<NotFoundPage />} />
                </Routes>
              </div>
            </main>

            <TelegramLinkPrompt onOpenSettings={() => setIsSettingsOpen(true)} />
            <MeetingUploadTray />
            <SettingsModal isOpen={isSettingsOpen} onClose={() => setIsSettingsOpen(false)} />
            <FeedbackModal isOpen={isFeedbackOpen} onClose={() => setIsFeedbackOpen(false)} />
          </>
        )}
      </div>
    </div>
  );
}

// Wrapper to keep open project tabs preserved for instant switching while syncing URL
function ProjectDetailsPageWrapper() {
  const { projectId } = useParams();
  const navigate = useNavigate();
  const { tabs, openTab } = useProjectTabs();

  if (!projectId) {
    navigate('/workspaces', { replace: true });
    return null;
  }

  // Ensure current projectId is included in render list even before tabs state updates
  const effectiveTabs = tabs.some(t => String(t.id) === String(projectId))
    ? tabs
    : [...tabs, { id: String(projectId), name: 'Loading…' }];

  return (
    <div className="flex-1 flex flex-col min-h-0">
      {effectiveTabs.map(tab => {
        const isCurrentActive = String(tab.id) === String(projectId);
        return (
          <div
            key={tab.id}
            className={isCurrentActive ? "flex-1 flex flex-col min-h-0" : "hidden"}
          >
            <ProjectDetailsPage
              projectId={tab.id}
              onProjectLoaded={(p) => openTab({ id: tab.id, name: p.name }, false)}
            />
          </div>
        );
      })}
    </div>
  );
}

export default function App() {
  return (
    <BrowserRouter>
      <ThemeProvider>
        <AuthProvider>
          <ToastProvider>
            <UpdateProvider>
              <ProjectTabsProvider>
                <AppShell />
              </ProjectTabsProvider>
            </UpdateProvider>
          </ToastProvider>
        </AuthProvider>
      </ThemeProvider>
    </BrowserRouter>
  );
}
