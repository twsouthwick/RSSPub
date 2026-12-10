<script lang="ts">
    import Header from "./components/Header.svelte";
    import LoginOverlay from "./components/LoginOverlay.svelte";
    import Popup from "./components/Popup.svelte";
    import FeedsSection from "./components/FeedsSection.svelte";
    import GenerationSection from "./components/GenerationSection.svelte";
    import CoverSection from "./components/CoverSection.svelte";
    import SchedulesSection from "./components/SchedulesSection.svelte";
    import DownloadsSection from "./components/DownloadsSection.svelte";
    import EmailConfigSection from "./components/EmailConfigSection.svelte";
    import GeneralConfigSection from "./components/GeneralConfigSection.svelte";
    import ReadItLaterSection from "./components/ReadItLaterSection.svelte";
    import DomainOverrideSection from "./components/DomainOverrideSection.svelte";
    import ApiTokensSection from "./components/ApiTokensSection.svelte";
    import Tabs from "./components/Tabs.svelte";
    import { onMount } from "svelte";
    import { api } from "./lib/api";
    import {
        isAuthenticated,
        authHeader,
        isLoginVisible,
        authMode,
        currentUser,
    } from "./lib/store";

    let activeTab = "Dashboard";
    $: tabs = [
        "Dashboard",
        "Configuration",
        "Read It Later",
        ...($authMode === "oidc" ? ["API Tokens"] : []),
        ...($currentUser?.is_admin ? ["Domain Override"] : []),
    ];
    $: if (!tabs.includes(activeTab)) activeTab = "Dashboard";

    function requireLogin() {
        isAuthenticated.set(false);
        authHeader.set(null);
        currentUser.set(null);
        isLoginVisible.set(true);
    }

    onMount(async () => {
        window.addEventListener("unauthorized", requireLogin);

        try {
            const res = await fetch("/auth/mode");
            const { mode } = await res.json();
            authMode.set(mode);
            // Sign-in sessions use cookies; stale Basic credentials would take precedence.
            if (mode === "oidc") authHeader.set(null);
        } catch (e) {
            console.warn("Failed to read authentication mode", e);
        }

        try {
            currentUser.set(await api("/auth/me"));
            isAuthenticated.set(true);
        } catch (e) {
            requireLogin();
        }
    });
</script>

<LoginOverlay />
<Popup />

{#if $isAuthenticated}
    <div class="container">
        <Header />

        <div class="tabs-container">
            <Tabs {tabs} bind:activeTab />
        </div>

        {#if activeTab === "Dashboard"}
            <main class="dashboard-grid">
                <div class="column left-col">
                    <FeedsSection />
                </div>

                <div class="column right-col">
                    <GenerationSection />
                    <DownloadsSection />
                </div>
            </main>
        {:else if activeTab === "Configuration"}
            <main class="dashboard-grid">
                <div class="column left-col">
                    <SchedulesSection />
                    <EmailConfigSection />
                </div>
                <div class="column right-col">
                    <CoverSection />
                    <GeneralConfigSection />
                </div>
            </main>
        {:else if activeTab === "Read It Later"}
            <main class="dashboard-grid">
                <div class="column left-col">
                    <ReadItLaterSection />
                </div>
            </main>
        {:else if activeTab === "API Tokens"}
            <main class="dashboard-grid">
                <div class="column left-col">
                    <ApiTokensSection />
                </div>
            </main>
        {:else if activeTab === "Domain Override"}
            <main class="dashboard-grid">
                <div class="column left-col">
                    <DomainOverrideSection />
                </div>
            </main>
        {/if}
    </div>
{:else}
    <!-- -->
{/if}

<style>
</style>
