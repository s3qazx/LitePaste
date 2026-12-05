/// 高置信凭据扫描：只检查 ASCII token，原文不复制、不写日志。
pub fn contains_secret(text: &str) -> bool {
    if text.lines().any(|line| line.find("-----BEGIN ").is_some_and(|p| line[p+11..].contains("PRIVATE KEY-----"))) { return true; }
    let b=text.as_bytes();
    let word=|c:u8| c.is_ascii_alphanumeric() || c==b'_';
    let token=|c:u8| word(c) || c==b'-';
    for i in 0..b.len() {
        if i>0 && token(b[i-1]) { continue; }
        let tail=&b[i..];
        for (prefix,min) in [("ghp_",36),("gho_",36),("ghu_",36),("ghs_",36),("ghr_",36),("github_pat_",40),("sk-proj-",32),("sk-",32),("xoxb-",20),("xoxa-",20),("xoxp-",20),("xoxr-",20),("xoxs-",20)] {
            if tail.starts_with(prefix.as_bytes()) {
                let rest=&tail[prefix.len()..];
                let n=rest.iter().take_while(|&&c| if prefix.starts_with("gh") { word(c) } else { token(c) }).count();
                if n>=min && rest.get(n).is_none_or(|&c|!token(c)) { return true; }
            }
        }
        for prefix in ["api","access","refresh","secret"] {
            if tail.len()<prefix.len() || !tail[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes()) { continue; }
            let mut rest=&tail[prefix.len()..];
            if rest.first().is_some_and(|c|matches!(c,b'_'|b'-')) { rest=&rest[1..]; }
            if rest.len()>=6 && rest[..6].eq_ignore_ascii_case(b"token_") && rest[6..].iter().take_while(|&&c|token(c)).count()>=24 { return true; }
        }
        if tail.starts_with(b"AKIA") || tail.starts_with(b"ASIA") {
            let n=tail[4..].iter().take_while(|&&c|c.is_ascii_uppercase() || c.is_ascii_digit()).count();
            if n==16 && tail.get(20).is_none_or(|&c|!token(c)) { return true; }
        }
        if tail.starts_with(b"eyJ") {
            let n=tail.iter().take_while(|&&c|token(c)||c==b'.').count();
            let mut parts=tail[..n].split(|&c|c==b'.');
            if (0..3).all(|_|parts.next().is_some_and(|p|p.len()>=8)) && parts.next().is_none() { return true; }
        }
        for key in ["api_key","secret_key","client_secret","access_token","refresh_token","auth_token","bearer"] {
            if tail.len()<key.len() || !tail[..key.len()].iter().zip(key.bytes()).all(|(&a,c)|a.to_ascii_lowercase()==c || (c==b'_' && a==b'-')) { continue; }
            let mut rest=&tail[key.len()..];
            if rest.first().is_some_and(|&c|token(c)) { continue; }
            if rest.first().is_some_and(|c|matches!(c,b'\''|b'"')) { rest=&rest[1..]; }
            rest=rest.trim_ascii_start();
            if !rest.first().is_some_and(|c|matches!(c,b':'|b'=')) { continue; }
            rest=rest[1..].trim_ascii_start();
            if rest.first().is_some_and(|c|matches!(c,b'\''|b'"')) { rest=&rest[1..]; }
            if rest.iter().take_while(|&&c|token(c)||b".~+/=".contains(&c)).count()>=24 { return true; }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn credentials_and_boundaries() {
        for (prefix,min) in [("ghp_",36),("gho_",36),("ghu_",36),("ghs_",36),("ghr_",36),("github_pat_",40),("sk-proj-",32),("sk-",32),("xoxb-",20),("xoxa-",20),("xoxp-",20),("xoxr-",20),("xoxs-",20)] {
            assert!(contains_secret(&format!("\"{prefix}{}\"","a".repeat(min))));
            // sk-proj- 的短一位样本仍满足通用 sk- 规则，两条规则取并集。
            if prefix != "sk-proj-" { assert!(!contains_secret(&format!("{prefix}{}","a".repeat(min-1))),"{prefix}"); }
        }
        for prefix in ["API_token_","Access-token_","refreshtoken_","SECRET_TOKEN_"] { assert!(contains_secret(&format!("{prefix}{}","a".repeat(24)))); }
        for key in ["API_KEY","secret-key","client_secret","access-token","refresh_token","AUTH_TOKEN","bearer"] { assert!(contains_secret(&format!("\"{key}\": \"{}\"","a".repeat(24)))); }
        for s in [format!("ghp_{}","a".repeat(36)),format!("github_pat_{}","b".repeat(40)),format!("sk-proj-{}","A-".repeat(16)),format!("xoxb-{}","1".repeat(20)),format!("Access_Token_{}","z".repeat(24)),"-----BEGIN OPENSSH PRIVATE KEY-----".into(),"AKIA1234567890ABCDEF".into(),"eyJabcde.abcdefgh.abcdefgh".into(),format!("{{\"client-secret\": \"{}\"}}","a".repeat(24)),format!("API_KEY='{}'","x".repeat(24))] { assert!(contains_secret(&s),"{s}"); }
        for s in ["普通文本", "验证码 123456", "api_key=short", "xAKIA1234567890ABCDEF", "AKIA1234567890ABCDEFG", "eyJabcde.abcdefgh.short", "-----BEGIN PUBLIC KEY-----"] { assert!(!contains_secret(s),"{s}"); }
        assert!(!contains_secret(&format!("prefixghp_{}","a".repeat(36))));
    }
}
