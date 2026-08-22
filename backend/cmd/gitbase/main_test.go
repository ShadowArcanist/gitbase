package main

import (
	"context"
	"os"
	"path/filepath"
	"testing"

	"github.com/shadowarcanist/gitbase/internal/db"
	"github.com/shadowarcanist/gitbase/internal/store"
)

func TestBackfillRepoSizesSkipsKnownSizes(t *testing.T) {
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

	backfillRepoSizes(st, repoDir)
	got, err := st.GetBySlug(context.Background(), repo.Slug)
	if err != nil {
		t.Fatal(err)
	}
	if got.SizeBytes != storedSize {
		t.Fatalf("size_bytes = %d, want %d", got.SizeBytes, storedSize)
	}
}

func TestBackfillRepoSizesFillsMissingSizes(t *testing.T) {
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

	path := filepath.Join(repoDir, repo.Slug+".git", "objects", "object")
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		t.Fatal(err)
	}
	const fileSize = 321
	if err := os.WriteFile(path, make([]byte, fileSize), 0o644); err != nil {
		t.Fatal(err)
	}

	backfillRepoSizes(st, repoDir)
	got, err := st.GetBySlug(context.Background(), repo.Slug)
	if err != nil {
		t.Fatal(err)
	}
	if got.SizeBytes != fileSize {
		t.Fatalf("size_bytes = %d, want %d", got.SizeBytes, fileSize)
	}
}
