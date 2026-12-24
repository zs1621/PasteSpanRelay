"use strict";

(() => {
  const TOKEN_KEY = "pastespanAdminToken";
  const $ = (id) => document.getElementById(id);

  let adminToken = "";
  let issuedRoomId = null;
  let toastTimer = null;

  function defaultRelayUrl() {
    const scheme = location.protocol === "https:" ? "wss://" : "ws://";
    return `${scheme}${location.host}/v2/ws`;
  }

  function showToast(message, isError = false) {
    const el = $("toast");
    el.textContent = message;
    el.classList.toggle("error-toast", isError);
    el.hidden = false;
    if (toastTimer) clearTimeout(toastTimer);
    toastTimer = setTimeout(() => { el.hidden = true; }, 4200);
  }

  function setAuthState(connected) {
    const badge = $("authBadge");
    badge.textContent = connected ? "已连接" : "未连接";
    badge.classList.toggle("badge-ok", connected);
    badge.classList.toggle("badge-muted", !connected);
    $("loginPanel").hidden = connected;
    $("workspace").hidden = !connected;
  }

  function showLoginError(message) {
    const el = $("loginError");
    if (!message) {
      el.hidden = true;
      el.textContent = "";
      return;
    }
    el.textContent = message;
    el.hidden = false;
  }

  async function api(path, options = {}) {
    const headers = { "Authorization": `Bearer ${adminToken}` };
    if (options.body !== undefined) headers["Content-Type"] = "application/json";
    const response = await fetch(path, { ...options, headers });
    const text = await response.text();
    let data = null;
    if (text) {
      try { data = JSON.parse(text); } catch (_) { data = null; }
    }
    if (!response.ok) {
      if (response.status === 401) {
        setAuthState(false);
        showLoginError("管理令牌无效，请重新输入。");
      }
      throw new Error((data && data.error) || `请求失败 (${response.status})`);
    }
    return data;
  }

  async function copyText(text, okMessage = "已复制") {
    try {
      await navigator.clipboard.writeText(text);
      showToast(okMessage);
    } catch (_) {
      const area = document.createElement("textarea");
      area.value = text;
      area.style.position = "fixed";
      area.style.opacity = "0";
      document.body.appendChild(area);
      area.select();
      try { document.execCommand("copy"); showToast(okMessage); }
      catch (_) { showToast("复制失败，请手动选择文本", true); }
      area.remove();
    }
  }

  function downloadToml(name, toml) {
    const blob = new Blob([toml], { type: "application/toml;charset=utf-8" });
    const url = URL.createObjectURL(blob);
    const link = document.createElement("a");
    link.href = url;
    link.download = `device-${name}.toml`;
    document.body.appendChild(link);
    link.click();
    link.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  }

  function makeButton(label, classes, handler) {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = classes;
    btn.textContent = label;
    btn.addEventListener("click", async () => {
      btn.disabled = true;
      try { await handler(); }
      catch (err) { showToast(err.message || String(err), true); }
      finally { btn.disabled = false; }
    });
    return btn;
  }

  function relayUrlValue() {
    return $("relayUrlInput").value.trim() || defaultRelayUrl();
  }

  function renderRooms(rooms) {
    const container = $("rooms");
    container.replaceChildren();
    if (!rooms.length) {
      const empty = document.createElement("div");
      empty.className = "empty";
      empty.textContent = "还没有房间。先在上方填写设备名创建第一个房间。";
      container.appendChild(empty);
      return;
    }

    for (const room of rooms) {
      const card = document.createElement("article");
      card.className = "room";

      const head = document.createElement("div");
      head.className = "room-head";
      const title = document.createElement("h3");
      title.textContent = `${room.devices.length} 台设备`;
      const id = document.createElement("code");
      id.className = "room-id";
      id.textContent = room.id;
      head.append(title, id);

      const list = document.createElement("ul");
      list.className = "devices";
      for (const device of room.devices) {
        const row = document.createElement("li");
        row.className = "device";

        const nameWrap = document.createElement("span");
        nameWrap.className = "device-name";
        const dot = document.createElement("span");
        dot.className = `dot${device.online ? " online" : ""}`;
        const name = document.createElement("span");
        name.textContent = device.name;
        const state = document.createElement("span");
        state.className = "device-state";
        state.textContent = device.online ? "在线" : "离线";
        nameWrap.append(dot, name, state);

        const remove = makeButton("移除", "danger small", async () => {
          if (!confirm(`移除设备 ${device.name}？\n\n房间剩余设备会全部重新生成配对配置，旧配置立即失效。`)) return;
          const bundle = await api(`/api/admin/rooms/${encodeURIComponent(room.id)}/devices/remove`, {
            method: "POST",
            body: JSON.stringify({ name: device.name, relay_url: relayUrlValue() }),
          });
          renderBundle(bundle);
          await loadRooms();
        });
        if (room.devices.length <= 2) {
          remove.disabled = true;
          remove.title = "房间至少需要 2 台设备；如需解散请删除房间";
        }
        row.append(nameWrap, remove);
        list.appendChild(row);
      }

      const tools = document.createElement("div");
      tools.className = "room-tools";

      const addWrap = document.createElement("div");
      addWrap.className = "add-device";
      const addInput = document.createElement("input");
      addInput.type = "text";
      addInput.placeholder = "新设备名（如 ipad）";
      addInput.spellcheck = false;
      const addButton = makeButton("添加设备", "secondary small", async () => {
        const name = addInput.value.trim();
        if (!name) return showToast("请输入新设备名", true);
        if (!confirm(`添加设备 ${name}？\n\n该房间所有设备会重新生成配对配置，旧配置立即失效。`)) return;
        const bundle = await api(`/api/admin/rooms/${encodeURIComponent(room.id)}/devices/add`, {
          method: "POST",
          body: JSON.stringify({ name, relay_url: relayUrlValue() }),
        });
        addInput.value = "";
        renderBundle(bundle);
        await loadRooms();
      });
      addWrap.append(addInput, addButton);

      const rotate = makeButton("重新生成全部配对", "secondary small", async () => {
        if (!confirm("重新生成这个房间全部设备的配对配置？\n\n所有旧令牌会立即失效，每台设备都需要重新导入新配置。")) return;
        const bundle = await api(`/api/admin/rooms/${encodeURIComponent(room.id)}/rotate`, {
          method: "POST",
          body: JSON.stringify({ relay_url: relayUrlValue() }),
        });
        renderBundle(bundle);
        await loadRooms();
      });

      const removeRoom = makeButton("删除房间", "danger small", async () => {
        if (!confirm("删除整个房间？\n\n所有在线设备会立即断开，且无法恢复。")) return;
        await api(`/api/admin/rooms/${encodeURIComponent(room.id)}/delete`, {
          method: "POST",
          body: JSON.stringify({}),
        });
        if (issuedRoomId === room.id) {
          issuedRoomId = null;
          $("issuedPanel").hidden = true;
          $("issuedList").replaceChildren();
        }
        showToast("房间已删除");
        await loadRooms();
      });

      tools.append(addWrap, rotate, removeRoom);
      card.append(head, list, tools);
      container.appendChild(card);
    }
  }

  function renderBundle(bundle) {
    issuedRoomId = bundle.room_id;
    $("issuedPanel").hidden = false;
    $("issuedMeta").textContent = `房间 ${bundle.room_id} · ${bundle.devices.join(", ")} · ${bundle.relay_url}`;
    const list = $("issuedList");
    list.replaceChildren();

    for (const pairing of bundle.pairings) {
      const card = document.createElement("article");
      card.className = "pairing-card";

      const qr = document.createElement("div");
      qr.className = "qr";
      try {
        const code = qrcode(0, "M");
        code.addData(pairing.link);
        code.make();
        qr.innerHTML = code.createSvgTag({
          cellSize: 4,
          margin: 12,
          scalable: true,
          alt: `PasteSpan ${pairing.device_name} pairing QR`,
        });
      } catch (err) {
        qr.textContent = "二维码生成失败，请使用配对链接";
        console.error(err);
      }

      const body = document.createElement("div");
      body.className = "pairing-body";
      const heading = document.createElement("h3");
      heading.textContent = pairing.device_name;

      const linkRow = document.createElement("div");
      linkRow.className = "link-row";
      const linkInput = document.createElement("input");
      linkInput.type = "text";
      linkInput.readOnly = true;
      linkInput.value = pairing.link;
      linkInput.addEventListener("focus", () => linkInput.select());
      const copyLink = makeButton("复制配对链接", "secondary small", () =>
        copyText(pairing.link, "已复制配对链接（含设备令牌，请勿分享）"));
      linkRow.append(linkInput, copyLink);

      const actions = document.createElement("div");
      actions.className = "pairing-actions";
      const download = makeButton("下载 TOML", "primary small", () => {
        downloadToml(pairing.device_name, pairing.toml);
      });
      const copyToml = makeButton("复制 TOML", "secondary small", () =>
        copyText(pairing.toml, "已复制 TOML（含设备令牌，请勿分享）"));
      actions.append(download, copyToml);

      const details = document.createElement("details");
      const summary = document.createElement("summary");
      summary.textContent = "查看配对 TOML";
      const pre = document.createElement("pre");
      pre.className = "code";
      pre.textContent = pairing.toml;
      details.append(summary, pre);

      body.append(heading, linkRow, actions, details);
      card.append(qr, body);
      list.appendChild(card);
    }
  }

  async function loadRooms() {
    const rooms = await api("/api/admin/rooms", { method: "GET" });
    renderRooms(rooms);
  }

  async function connect() {
    const token = $("tokenInput").value.trim();
    showLoginError("");
    if (!token) {
      showLoginError("请输入管理令牌。");
      return;
    }
    adminToken = token;
    try {
      await loadRooms();
      sessionStorage.setItem(TOKEN_KEY, token);
      setAuthState(true);
      if (!$("relayUrlInput").value.trim()) $("relayUrlInput").value = defaultRelayUrl();
      showToast("管理令牌验证成功");
    } catch (err) {
      adminToken = "";
      showLoginError(err.message || "验证失败");
    }
  }

  document.addEventListener("DOMContentLoaded", () => {
    $("relayUrlInput").value = defaultRelayUrl();
    const saved = sessionStorage.getItem(TOKEN_KEY) || "";
    if (saved) {
      $("tokenInput").value = saved;
      connect();
    }

    $("connectBtn").addEventListener("click", connect);
    $("tokenInput").addEventListener("keydown", (event) => {
      if (event.key === "Enter") connect();
    });
    $("refreshBtn").addEventListener("click", async () => {
      try {
        await loadRooms();
        showToast("房间状态已刷新");
      } catch (err) { showToast(err.message || String(err), true); }
    });
    $("createBtn").addEventListener("click", async () => {
      const btn = $("createBtn");
      btn.disabled = true;
      try {
        const devices = $("devicesInput").value.split(/[\s,，]+/).map((s) => s.trim()).filter(Boolean);
        const bundle = await api("/api/admin/rooms", {
          method: "POST",
          body: JSON.stringify({ devices, relay_url: relayUrlValue() }),
        });
        renderBundle(bundle);
        await loadRooms();
        showToast("房间已创建，请立即保存配对配置");
      } catch (err) {
        showToast(err.message || String(err), true);
      } finally {
        btn.disabled = false;
      }
    });
    $("closeIssuedBtn").addEventListener("click", () => {
      issuedRoomId = null;
      $("issuedPanel").hidden = true;
      $("issuedList").replaceChildren();
    });

    setInterval(async () => {
      if (!adminToken || $("workspace").hidden) return;
      try { await loadRooms(); } catch (_) { /* keep the UI usable during transient errors */ }
    }, 5000);
  });
})();
