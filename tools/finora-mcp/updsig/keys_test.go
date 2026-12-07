package updsig

import (
	"os"
	"testing"
)

// The production keys, pinned: an accidental edit of keys.txt fails here. Changing them is a key rotation (docs/release-signing.md).
const (
	primaryKeyLine = "RWQZbNhzahcUtHb50NmguZ/C3ZRGdJyNrQORALiWrxjXsuqDI1BA59B3"
	primaryKeyID   = "B414176A73D86C19"
	backupKeyLine  = "RWRHwz6NbJGJaNKa9alCsXw+uQ/WnXQQ2NW7Dd9osp0J8U/0j50LDoEw"
	backupKeyID    = "6889916C8D3EC347"
)

// The built-in keys are what keys.txt says: exactly the primary and the backup, in this order, never the TEST-ONLY key.
func TestBuiltInKeys(t *testing.T) {
	keys, err := TrustedKeys()
	if err != nil {
		t.Fatalf("keys.txt: %v", err)
	}
	test := testKey(t).Public()
	for _, k := range keys {
		if k.ID == test.ID || k.Pub.Equal(test.Pub) {
			t.Fatal("the TEST-ONLY key is in keys.txt")
		}
	}
	if len(keys) != 2 {
		t.Fatalf("keys.txt has %d keys, want the primary and the backup", len(keys))
	}
	if keys[0].ID == keys[1].ID {
		t.Fatal("the two keys have the same id")
	}
	for i, want := range []struct{ line, id string }{{primaryKeyLine, primaryKeyID}, {backupKeyLine, backupKeyID}} {
		if keys[i].Format() != want.line || KeyIDString(keys[i].ID) != want.id {
			t.Errorf("key %d is %s (id %s), want %s (id %s)", i+1, keys[i].Format(), KeyIDString(keys[i].ID), want.line, want.id)
		}
	}
}

// A distribution build (FINORA_DIST set) must not be made without the two keys: every update check would fail.
func TestADistributionBuildNeedsBothKeys(t *testing.T) {
	if os.Getenv("FINORA_DIST") == "" {
		t.Skip("FINORA_DIST is not set")
	}
	if keys, err := TrustedKeys(); err != nil || len(keys) != 2 {
		t.Fatalf("keys.txt must hold exactly 2 valid keys for a distribution build: %d keys, %v", len(keys), err)
	}
}
