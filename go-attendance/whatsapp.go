package main

import (
	"bytes"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"strings"
	"time"
)

const waBridgeURL = "http://127.0.0.1:8769"

func pickConnectedBridgeAccount(client *http.Client) (string, error) {
	resp, err := client.Get(waBridgeURL + "/metrics")
	if err != nil {
		return "", fmt.Errorf("wa-bridge not reachable at %s: %w", waBridgeURL, err)
	}
	defer resp.Body.Close()
	if resp.StatusCode != 200 {
		return "", fmt.Errorf("wa-bridge /metrics returned HTTP %d", resp.StatusCode)
	}
	var payload struct {
		Accounts []struct {
			AccID     string `json:"acc_id"`
			Connected bool   `json:"connected"`
		} `json:"accounts"`
	}
	if err := json.NewDecoder(resp.Body).Decode(&payload); err != nil {
		return "", err
	}
	first := ""
	for _, a := range payload.Accounts {
		id := strings.TrimSpace(a.AccID)
		if a.Connected && id != "" {
			if id == "acc1" {
				return id, nil
			}
			if first == "" {
				first = id
			}
		}
	}
	if first == "" {
		return "", fmt.Errorf("wa-bridge is running, but no WhatsApp account is currently connected")
	}
	return first, nil
}

func sendViaWaBridge(phone, caption string, attachmentPaths []string) error {
	client := &http.Client{Timeout: 60 * time.Second}
	accID, err := pickConnectedBridgeAccount(client)
	if err != nil {
		return err
	}
	sendOne := func(msg, filePath string) error {
		payload := map[string]any{
			"phone":            phone,
			"message":          msg,
			"separate_caption": false,
		}
		if filePath != "" {
			payload["image_path"] = filePath
		}
		b, _ := json.Marshal(payload)
		resp, err := client.Post(waBridgeURL+"/accounts/"+accID+"/send", "application/json", bytes.NewReader(b))
		if err != nil {
			return err
		}
		defer resp.Body.Close()
		raw, _ := io.ReadAll(resp.Body)
		var out struct {
			OK    bool   `json:"ok"`
			Error string `json:"error"`
		}
		_ = json.Unmarshal(raw, &out)
		if resp.StatusCode == 200 && out.OK {
			return nil
		}
		if out.Error != "" {
			return fmt.Errorf("wa-bridge (%s) send failed: %s", accID, out.Error)
		}
		return fmt.Errorf("wa-bridge (%s) HTTP %d: %s", accID, resp.StatusCode, string(raw))
	}
	if len(attachmentPaths) == 0 {
		return sendOne(caption, "")
	}
	for i, fp := range attachmentPaths {
		msg := ""
		if i == 0 {
			msg = caption
		}
		if err := sendOne(msg, fp); err != nil {
			return err
		}
	}
	return nil
}
