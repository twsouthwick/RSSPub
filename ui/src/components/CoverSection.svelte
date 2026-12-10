<script lang="ts">
    import { onDestroy, onMount } from "svelte";
    import { api, apiFetch } from "../lib/api";

    let coverSrc = "";
    let isUploading = false;
    let uploadStatus = "";
    let statusColor = "";
    let fileInput: HTMLInputElement;
    let rssTitle = "";
    let titleLoaded = false;
    let savingTitle = false;
    let titleStatus = "";

    // Covers are per user, so the preview must be fetched with the user's credentials.
    async function loadCover() {
        try {
            const res = await apiFetch("/cover/image");
            if (!res.ok) return;
            const url = URL.createObjectURL(await res.blob());
            if (coverSrc) URL.revokeObjectURL(coverSrc);
            coverSrc = url;
        } catch (e) {
            console.error("Failed to load cover", e);
        }
    }

    onDestroy(() => {
        if (coverSrc) URL.revokeObjectURL(coverSrc);
    });

    onMount(async () => {
        loadCover();
        try {
            const config = await api("/cover/title");
            rssTitle = config.title;
            titleLoaded = true;
        } catch (e: any) {
            titleStatus = "Failed to load title: " + e.message;
        }
    });

    async function saveTitle() {
        savingTitle = true;
        titleStatus = "";
        try {
            const config = await api("/cover/title", "POST", { title: rssTitle });
            rssTitle = config.title;
            titleStatus = "Title saved.";
        } catch (e: any) {
            titleStatus = "Failed to save title: " + e.message;
        } finally {
            savingTitle = false;
        }
    }

    async function uploadCover(event: Event) {
        if (!fileInput.files || fileInput.files.length === 0) return;

        const file = fileInput.files[0];
        const formData = new FormData();
        formData.append("cover", file);

        isUploading = true;
        uploadStatus = "Uploading...";
        statusColor = "var(--text-secondary)";

        try {
            const res = await apiFetch("/cover", {
                method: "POST",
                body: formData,
            });

            if (res.ok) {
                uploadStatus = "Cover updated successfully!";
                statusColor = "var(--accent-green)";
                await loadCover();
                fileInput.value = "";
            } else {
                throw new Error(await res.text());
            }
        } catch (e: any) {
            uploadStatus = "Error: " + e.message;
            statusColor = "var(--danger)";
        } finally {
            isUploading = false;
        }
    }
</script>

<section id="cover-section" class="card">
    <div class="card-header">
        <h2>Cover Image</h2>
    </div>
    <div class="cover-wrapper">
        <div class="current-cover">
            <div class="cover-overlay">
                <span>DAILY RSS DIGEST<br />(Cover Preview)</span>
            </div>
            {#if coverSrc}<img id="cover-preview" src={coverSrc} alt="Book Cover" />{/if}
        </div>
        <div class="upload-cover">
            <label for="cover-file" class="upload-label">Replace Cover</label>
            <form on:submit|preventDefault={uploadCover} id="upload-cover-form">
                <div class="file-input-wrapper">
                    <input
                        type="file"
                        id="cover-file"
                        name="cover"
                        accept="image/jpeg"
                        required
                        bind:this={fileInput}
                    />
                </div>
                <button type="submit" class="add-btn" disabled={isUploading}>
                    Upload
                </button>
            </form>
            <div id="upload-status" style="color: {statusColor}">
                {uploadStatus}
            </div>
        </div>
    </div>
    <form on:submit|preventDefault={saveTitle} class="form-group">
        <label for="rss-title">RSS EPUB Title</label>
        <div class="input-group">
            <input
                type="text"
                id="rss-title"
                bind:value={rssTitle}
                placeholder="RSS Digest"
                disabled={!titleLoaded || savingTitle}
            />
            <button type="submit" class="add-btn" disabled={!titleLoaded || savingTitle}>
                Save Title
            </button>
        </div>
        {#if titleStatus}<span role="status">{titleStatus}</span>{/if}
    </form>
</section>
