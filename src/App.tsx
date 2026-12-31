import type { ReactNode } from "react"
import { BrowserRouter, Navigate, Route, Routes } from "react-router-dom"
import AppShell from "@/components/AppShell"
import ForceUpdateGate from "@/components/ForceUpdateGate"
import HomePage from "@/components/HomePage"
import LoginPage from "@/components/LoginPage"
import NodesPage from "@/components/NodesPage"
import ProfilePage from "@/components/ProfilePage"
import ForgotPasswordPage from "@/components/ForgotPasswordPage"
import RegisterPage from "@/components/RegisterPage"
import StartupLoadingScreen from "@/components/StartupLoadingScreen"
import WindowTitleBar from "@/components/WindowTitleBar"
import { AlertProvider } from "@/contexts/AlertContext"
import { AuthProvider, useAuth } from "@/contexts/AuthContext"
import { EngineProvider } from "@/contexts/EngineContext"
import { SubsProvider } from "@/contexts/SubsContext"
import { resolveAuthGate } from "@/lib/auth-route"

function AuthBootScreen() {
  return <StartupLoadingScreen message="正在检查登录状态…" />
}

/** Auth restore first — never send a restoring session to /login. Subs do not gate. */
function RequireAuth({ children }: { children: ReactNode }) {
  const { user, authChecking } = useAuth()
  const decision = resolveAuthGate({
    checking: authChecking,
    hasUser: Boolean(user),
    kind: "protected",
  })
  if (decision === "wait") {
    return <AuthBootScreen />
  }
  if (decision === "login") {
    return <Navigate to="/login" replace />
  }
  return children
}

function GuestOnly({ children }: { children: ReactNode }) {
  const { user, authChecking } = useAuth()
  const decision = resolveAuthGate({
    checking: authChecking,
    hasUser: Boolean(user),
    kind: "guest",
  })
  if (decision === "wait") {
    return <AuthBootScreen />
  }
  if (decision === "home") {
    return <Navigate to="/" replace />
  }
  return children
}

function AppRoutes() {
  return (
    <Routes>
      <Route
        path="/login"
        element={
          <GuestOnly>
            <LoginPage />
          </GuestOnly>
        }
      />
      <Route
        path="/register"
        element={
          <GuestOnly>
            <RegisterPage />
          </GuestOnly>
        }
      />
      <Route
        path="/forgot-password"
        element={
          <GuestOnly>
            <ForgotPasswordPage />
          </GuestOnly>
        }
      />
      <Route
        element={
          <RequireAuth>
            <AppShell />
          </RequireAuth>
        }
      >
        <Route path="/" element={<HomePage />} />
        <Route path="/nodes" element={<NodesPage />} />
        <Route path="/profile" element={<ProfilePage />} />
      </Route>
      <Route path="*" element={<Navigate to="/" replace />} />
    </Routes>
  )
}

export default function App() {
  return (
    <ForceUpdateGate>
      <AlertProvider>
        <div className="flex h-full min-h-0 w-full flex-1 flex-col overflow-hidden bg-white dark:bg-background">
          <AuthProvider>
            <SubsProvider>
              <EngineProvider>
                <WindowTitleBar />
                <BrowserRouter>
                  <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
                    <AppRoutes />
                  </div>
                </BrowserRouter>
              </EngineProvider>
            </SubsProvider>
          </AuthProvider>
        </div>
      </AlertProvider>
    </ForceUpdateGate>
  )
}
