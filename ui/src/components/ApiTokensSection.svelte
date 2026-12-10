<script lang="ts">
    import { onMount } from "svelte";
    import { api } from "../lib/api";
    import { popup } from "../lib/store";

    interface ApiToken {
        id: number;
        name: string;
        created_at: string;
        last_used_at: string | null;
    }

    let tokens: ApiToken[] = [];
    let name = "";
    let creating = false;
    let newSecret = "";

    async function loadTokens() {
        try {
            tokens = (await api("/auth/tokens")) ?? [];
        } catch (e) {
            console.error(e);
        }
    }

    async function createToken() {
        creating = true;
        try {
            const created = await api("/auth/tokens", "POST", { name: name.trim() });
            newSecret = created.secret;
            name = "";
            await loadTokens();
        } catch (e: any) {
            popup.set({
                visible: true,
                title: "Failed to create token",
                message: e.message,
                isError: true,
            });
        } finally {
            creating = false;
        }
    }

    function revokeToken(token: ApiToken) {
        popup.set({
            visible: true,
            title: "Revoke token",
            message: `Devices using "${token.name}" will no longer be able to connect.`,
            isError: false,
            type: "confirm",
            onConfirm: async () => {
                try {
                    await api(`/auth/tokens/${token.id}`, "DELETE");
                    await loadTokens();
                } catch (e) {
                    console.error(e);
                }
            },
            onCancel: () => {},
        });
    }

    onMount(loadTokens);
</script>

<div class="card">
    <div class="ril-header">
        <h2>API Tokens</h2>
    </div>
    <p class="ril-meta">
        Use a token for e-readers, OPDS clients and the browser extension. Enter it as the
        password (any username) or send it as a bearer token. Tokens act as your account.
    </p>

    <form class="ril-add-form" on:submit|preventDefault={createToken}>
        <input type="text" placeholder="Token name, e.g. Kobo" maxlength="100" bind:value={name} />
        <button class="btn secondary" type="submit" disabled={creating || !name.trim()}>
            {creating ? "Creating..." : "Create"}
        </button>
    </form>

    {#if newSecret}
        <div class="form-group">
            <label for="new-token">Copy this token now; it won't be shown again.</label>
            <input id="new-token" type="text" readonly value={newSecret} on:focus={(e) => e.currentTarget.select()} />
        </div>
    {/if}

    <div class="ril-list">
        {#each tokens as token (token.id)}
            <div class="ril-item">
                <div class="ril-info">
                    <div class="ril-title">{token.name}</div>
                    <div class="ril-meta">
                        Created {new Date(token.created_at).toLocaleString()}
                        · {token.last_used_at
                            ? `Last used ${new Date(token.last_used_at).toLocaleString()}`
                            : "Never used"}
                    </div>
                </div>
                <div class="ril-actions">
                    <button class="btn text danger" on:click={() => revokeToken(token)}>Revoke</button>
                </div>
            </div>
        {:else}
            <p class="ril-meta">No tokens yet.</p>
        {/each}
    </div>
</div>
