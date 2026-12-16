use super::super::normalize_host;
use super::{bridge_locked, bridges, endpoint, endpoint_for, validate, ResolvedProxy};

/// 显式双跳链：`front`（第一跳）→ `target`（第二跳）→ 目标站点。
/// 两跳均支持 HTTP 与 SOCKS5；若第一跳自身开启了非直连，则先经系统代理建桥。
pub(crate) fn chain_pair(
    front: &ResolvedProxy,
    target: &ResolvedProxy,
) -> Result<ResolvedProxy, String> {
    validate(front)?;
    validate(target)?;
    let mut front_clean = front.clone();
    front_clean.host = normalize_host(&front.host)?;
    let mut target_clean = target.clone();
    target_clean.host = normalize_host(&target.host)?;
    if front_clean.host == target_clean.host && front_clean.port == target_clean.port {
        return Err("第一跳与第二跳代理不能使用同一个地址和端口".to_string());
    }
    let upstream = if front_clean.non_direct {
        endpoint(&front_clean)?
    } else {
        front_clean
    };
    let mut entries = bridges().lock().map_err(|_| "链式代理转发不可用")?;
    let bridge = bridge_locked(&mut entries, &target_clean, &upstream)?;
    let mut out = endpoint_for(&target_clean, &bridge);
    out.source = "chain".to_string();
    out.label = format!("{} → {}", front.label, target.label);
    Ok(out)
}
