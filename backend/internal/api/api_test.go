package api

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"testing"

	"github.com/shadowarcanist/gitbase/internal/config"
	"github.com/shadowarcanist/gitbase/internal/db"
	"github.com/shadowarcanist/gitbase/internal/store"
)

func TestStatsUsesStoredRepositorySize(t *testing.T) {
	dataDir := t.TempDir()
	repoDir := filepath.Join(dataDir, "repos")
	dbh, err := db.Open(filepath.Join(dataDir, "app.db"))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = dbh.Close() })
	if err := db.Migrate(dbh); err != nil {
		t.Fatal(err)
	}

	st := store.New(dbh)
	repo, err := st.Create(context.Background(), store.Repo{
		Slug: "default/example",
		Name: "example",
	})
	if err != nil {
		t.Fatal(err)
	}
	const storedSize = int64(123)
	if err := st.UpdateSizeBytes(context.Background(), repo.ID, storedSize); err != nil {
		t.Fatal(err)
	}

	path := filepath.Join(repoDir, repo.Slug+".git", "objects", "large-object")
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path, make([]byte, 1024*1024), 0o644); err != nil {
		t.Fatal(err)
	}

	srv := &Server{
		Cfg:   config.Config{DataDir: dataDir, RepoDir: repoDir},
		Store: st,
	}
	recorder := httptest.NewRecorder()
	srv.stats(recorder, httptest.NewRequest(http.MethodGet, "/api/stats", nil))
	if recorder.Code != http.StatusOK {
		t.Fatalf("status = %d, body = %s", recorder.Code, recorder.Body.String())
	}

	var got StatsResp
	if err := json.NewDecoder(recorder.Body).Decode(&got); err != nil {
		t.Fatal(err)
	}
	nonRepoSize := dirSize(dataDir) - dirSize(repoDir)
	want := nonRepoSize + storedSize
	if got.DiskUsed != want {
		t.Fatalf("disk_used = %d, want %d", got.DiskUsed, want)
	}
}
