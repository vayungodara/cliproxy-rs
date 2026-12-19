package helps

// Replays cliproxy-rs's go_device_profile_home.json scenarios through Go's
// resolveClaudeDeviceProfileHome and writes the calls and profiles it records.
// Copy it into the reference's internal/runtime/executor/helps and run (README.md):
// ZZ_IN=<json> ZZ_OUT=<json> ZZ_SOURCE=<source> go test -run TestZZProfileHome ./internal/runtime/executor/helps/

import (
	"context"
	"encoding/json"
	"net/http"
	"os"
	"testing"
	"time"

	"github.com/router-for-me/CLIProxyAPI/v8/internal/config"
	homekv "github.com/router-for-me/CLIProxyAPI/v8/internal/home"
	cliproxyauth "github.com/router-for-me/CLIProxyAPI/v8/sdk/cliproxy/auth"
)

type zzKV struct {
	values map[string]string
	calls  []any
}

func (k *zzKV) KVGet(_ context.Context, key string) ([]byte, bool, error) {
	k.calls = append(k.calls, []any{"get", key})
	v, ok := k.values[key]
	return []byte(v), ok, nil
}
func (k *zzKV) KVSet(_ context.Context, key string, value []byte, opts homekv.KVSetOptions) (bool, error) {
	k.calls = append(k.calls, []any{"set", key, string(value), opts.EX.Milliseconds()})
	k.values[key] = string(value)
	return true, nil
}
func (k *zzKV) KVSetNX(_ context.Context, key string, value []byte, ttl time.Duration) (bool, error) {
	k.calls = append(k.calls, []any{"setnx", key, string(value), ttl.Milliseconds()})
	if _, ok := k.values[key]; ok {
		return false, nil
	}
	k.values[key] = string(value)
	return true, nil
}
func (k *zzKV) KVExpire(_ context.Context, key string, ttl time.Duration) (bool, error) {
	k.calls = append(k.calls, []any{"expire", key, ttl.Milliseconds()})
	_, ok := k.values[key]
	return ok, nil
}

func TestZZProfileHome(t *testing.T) {
	raw, err := os.ReadFile(os.Getenv("ZZ_IN"))
	if err != nil {
		t.Skip("ZZ_IN")
	}
	var golden struct {
		Cases []struct {
			Scenario map[string]any `json:"scenario"`
		} `json:"cases"`
	}
	if err := json.Unmarshal(raw, &golden); err != nil {
		t.Fatal(err)
	}
	var out []any
	for _, c := range golden.Cases {
		sc := c.Scenario
		kv := &zzKV{values: map[string]string{}}
		if preset, ok := sc["preset"].(map[string]any); ok {
			for k, v := range preset {
				kv.values[k] = v.(string)
			}
		}
		conf, _ := sc["config"].(map[string]any)
		get := func(k, def string) string {
			if v, ok := conf[k].(string); ok && v != "" {
				return v
			}
			return def
		}
		cfg := &config.Config{}
		cfg.ClaudeHeaderDefaults = config.ClaudeHeaderDefaults{
			UserAgent:      get("user-agent", "claude-cli/2.1.280 (external, cli)"),
			PackageVersion: get("package-version", "0.112.1"),
			RuntimeVersion: "v26.3.0",
			OS:             get("os", ""),
			Arch:           get("arch", ""),
		}
		var results []any
		for _, s := range sc["steps"].([]any) {
			step := s.(map[string]any)
			headers := http.Header{}
			for k, v := range step["headers"].(map[string]any) {
				headers.Set(k, v.(string))
			}
			var auth *cliproxyauth.Auth
			if id := step["auth"].(string); id != "" {
				auth = &cliproxyauth.Auth{ID: id}
			}
			kv.calls = nil
			p, errResolve := resolveClaudeDeviceProfileHome(context.Background(), kv, auth, step["api_key"].(string), headers, cfg)
			res := map[string]any{"calls": kv.calls}
			if kv.calls == nil {
				res["calls"] = []any{}
			}
			if errResolve != nil {
				res["error"] = errResolve.Error()
			} else {
				res["profile"] = []string{p.UserAgent, p.PackageVersion, p.RuntimeVersion, p.OS, p.Arch}
			}
			results = append(results, res)
		}
		out = append(out, map[string]any{"scenario": sc, "results": results})
	}
	enc, _ := json.MarshalIndent(map[string]any{"source": os.Getenv("ZZ_SOURCE"), "cases": out}, "", " ")
	if err := os.WriteFile(os.Getenv("ZZ_OUT"), append(enc, '\n'), 0o644); err != nil {
		t.Fatal(err)
	}
}
