//! Minimal device registration and WS-Trust RST2 protocol client.
//!
//! Implements the public Microsoft Live device-credential and token exchange
//! messages needed to obtain an Xbox Live RPS device ticket.

use super::AuthError;
use super::clep::HmacState;
use base64::prelude::*;
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use xmltree::{Element, EmitterConfig, XMLNode};

const RST_ENDPOINT: &str = "https://login.live.com/RST2.srf";
const DEVICE_REGISTER_ENDPOINT: &str = "https://login.live.com/ppsecure/deviceaddcredential.srf";
const LIVE_USER_AGENT: &str = "MSAWindows/55 (OS 10.0.26100.0.0 ge_release; IDK 10.0.26100.5074 ge_release; Cfg 16.000.29325.00; Test 0)";
const DEVICE_AUTH_HOSTING_APP: &str = "{DF60E2DF-88AD-4526-AE21-83D130EF0F68}";
const TOKEN_EXCHANGE_HOSTING_APP: &str = "{28C08266-F973-4AE6-FFE4-409B249F138F}";
const DEVICE_AUTH_SCOPE: &str = "http://Passport.NET/tb";
const DEVICE_TOKEN_SCOPE: &str = "scope=service::user.auth.xboxlive.com::MBI_SSL&api-version=2.0";
const TOKEN_BROKER_POLICY: &str = "TOKEN_BROKER";
const HMAC_KEY_LABEL: &str = "WS-SecureConversationWS-SecureConversation";
const XML_HEADER: &str = r#"<?xml version="1.0" encoding="UTF-8"?>"#;

const EXC_C14N: &str = "http://www.w3.org/2001/10/xml-exc-c14n#";
const RSA_SHA256: &str = "http://www.w3.org/2001/04/xmldsig-more#rsa-sha256";
const HMAC_SHA256: &str = "http://www.w3.org/2001/04/xmldsig-more#hmac-sha256";
const DIGEST_SHA256: &str = "http://www.w3.org/2001/04/xmlenc#sha256";

pub(super) struct DeviceRegistration {
    pub puid: String,
    pub hwid: String,
    pub device_id: String,
    pub splicense_block: String,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct LegacyDeviceToken {
    pub token_xml: String,
    pub proof_secret_b64: String,
    pub expires: String,
}

fn protocol_error(message: impl Into<String>) -> AuthError {
    AuthError::Protocol(message.into())
}

fn xml_escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            _ => escaped.push(character),
        }
    }
    escaped
}

fn xml_time(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn parse_xml(text: &str) -> Result<Element, AuthError> {
    Element::parse(text.as_bytes())
        .map_err(|error| protocol_error(format!("Xbox XML 解析失败：{error}")))
}

fn child<'a>(element: &'a Element, name: &str) -> Option<&'a Element> {
    element.children.iter().find_map(|node| match node {
        XMLNode::Element(child) if child.name == name => Some(child),
        _ => None,
    })
}

fn child_owned(element: &Element, name: &str) -> Result<Element, AuthError> {
    child(element, name)
        .cloned()
        .ok_or_else(|| protocol_error(format!("Xbox 响应缺少 {name} 元素")))
}

fn descendants<'a>(element: &'a Element, name: &str, output: &mut Vec<&'a Element>) {
    for node in &element.children {
        if let XMLNode::Element(child) = node {
            if child.name == name {
                output.push(child);
            }
            descendants(child, name, output);
        }
    }
}

fn find_descendant<'a>(element: &'a Element, name: &str) -> Option<&'a Element> {
    let mut found = Vec::new();
    descendants(element, name, &mut found);
    found.into_iter().next()
}

fn text_content(element: &Element) -> String {
    let mut output = String::new();
    for node in &element.children {
        match node {
            XMLNode::Text(text) | XMLNode::CData(text) => output.push_str(text),
            XMLNode::Element(child) => output.push_str(&text_content(child)),
            _ => {}
        }
    }
    output
}

fn trimmed_text(element: &Element) -> String {
    text_content(element).trim().to_string()
}

fn serialize_element(element: &Element) -> Result<String, AuthError> {
    let mut output = Vec::new();
    element
        .write_with_config(
            &mut output,
            EmitterConfig::new()
                .write_document_declaration(false)
                .perform_indent(false)
                .normalize_empty_elements(false),
        )
        .map_err(|error| protocol_error(format!("Xbox XML 序列化失败：{error}")))?;
    String::from_utf8(output)
        .map_err(|error| protocol_error(format!("Xbox XML 输出不是 UTF-8：{error}")))
}

fn clep_components(v2: &[u8; 2048], v4: &[u8; 2048]) -> String {
    let v2 = BASE64_STANDARD.encode(v2);
    let v4 = BASE64_STANDARD.encode(v4);
    format!(
        r#"<Component name="4113">AA==</Component><Component name="4101" error="-2147024894"></Component><Component name="8196">{v2}</Component><Component name="8197">{v4}</Component><Component name="4145">AQAAAA==</Component><Component name="4160" error="-2147024894"></Component><Component name="4161" error="-2147024894"></Component>"#
    )
}

/// Calls deviceaddcredential.srf with random device credentials and returns the
/// device license data issued by Microsoft.
pub(super) async fn register_device(
    client: &reqwest::Client,
    username: &str,
    password: &str,
    clep_v2: &[u8; 2048],
    clep_v4: &[u8; 2048],
) -> Result<DeviceRegistration, AuthError> {
    let components = clep_components(clep_v2, clep_v4);
    let body = format!(
        r#"{XML_HEADER}<DeviceAddRequest><ClientInfo name="IDCRL" version="1.0"><BinaryVersion>55</BinaryVersion></ClientInfo><Authentication><Membername>{}</Membername><Password>{}</Password></Authentication><DeviceInfo Id="DeviceInfo">{components}</DeviceInfo></DeviceAddRequest>"#,
        xml_escape(username),
        xml_escape(password)
    );
    let response = client
        .post(DEVICE_REGISTER_ENDPOINT)
        .header("User-Agent", LIVE_USER_AGENT)
        .header("Content-Type", "application/soap+xml")
        .body(body)
        .send()
        .await
        .map_err(AuthError::Http)?;
    let status = response.status();
    let text = response.text().await.map_err(AuthError::Http)?;
    if !status.is_success() {
        return Err(AuthError::XboxService {
            stage: "device-register",
            status: status.as_u16(),
            error_code: None,
        });
    }
    let document = parse_xml(&text)?;
    if document.attributes.get("Success").map(String::as_str) != Some("true") {
        return Err(protocol_error("Microsoft 设备注册未成功"));
    }
    let puid = find_descendant(&document, "puid")
        .map(trimmed_text)
        .ok_or_else(|| protocol_error("设备注册响应缺少 puid"))?;
    let hwid = find_descendant(&document, "HWDeviceID")
        .map(trimmed_text)
        .ok_or_else(|| protocol_error("设备注册响应缺少 HWDeviceID"))?;
    let license = find_descendant(&document, "License")
        .ok_or_else(|| protocol_error("设备注册响应缺少 License"))?;
    let binding = child(license, "Binding")
        .or_else(|| find_descendant(license, "Binding"))
        .ok_or_else(|| protocol_error("设备注册响应缺少 Binding"))?;
    let device_id = child(binding, "DeviceID")
        .or_else(|| find_descendant(binding, "DeviceID"))
        .map(trimmed_text)
        .unwrap_or_default();
    let splicense_block = find_descendant(license, "SPLicenseBlock")
        .map(trimmed_text)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| protocol_error("设备注册响应缺少 SPLicenseBlock"))?;
    Ok(DeviceRegistration {
        puid,
        hwid,
        device_id,
        splicense_block,
    })
}

#[derive(Clone, Copy)]
enum RequestAuth<'a> {
    Rsa(&'a rsa::PrivateKey),
    Hmac(&'a [u8; 32]),
}

struct EnvelopeInput<'a> {
    hosting_app: &'a str,
    sso_flags: &'a str,
    username: Option<&'a str>,
    encrypted_token_xml: Option<&'a str>,
    derived_nonce: Option<&'a str>,
    scope: &'a str,
    policy_uri: Option<&'a str>,
    auth: RequestAuth<'a>,
}

fn signature_reference(uri: &str) -> String {
    format!(
        r#"<Reference URI="{uri}"><Transforms><Transform Algorithm="{EXC_C14N}"></Transform></Transforms><DigestMethod Algorithm="{DIGEST_SHA256}"></DigestMethod><DigestValue></DigestValue></Reference>"#
    )
}

fn build_rst_envelope(input: &EnvelopeInput<'_>) -> String {
    let now = Utc::now();
    let created = xml_time(now);
    let expires = xml_time(now + Duration::minutes(5));
    let username_token = input
        .username
        .map(|username| {
            format!(
                r#"<wsse:UsernameToken wsu:Id="devicesoftware"><wsse:Username>{}</wsse:Username></wsse:UsernameToken>"#,
                xml_escape(username)
            )
        })
        .unwrap_or_default();
    let encrypted_data = input.encrypted_token_xml.unwrap_or_default();
    let derived_key_token = input
        .derived_nonce
        .map(|nonce| {
            format!(
                r#"<wssc:DerivedKeyToken wsu:Id="SignKey" Algorithm="urn:liveid:SP800108_CTR_HMAC_SHA256_DOUBLEDERIVED"><wsse:RequestedTokenReference><wsse:KeyIdentifier ValueType="http://docs.oasis-open.org/wss/2004/XX/oasis-2004XX-wss-saml-token-profile-1.0#SAMLAssertionID"></wsse:KeyIdentifier><wsse:Reference URI=""></wsse:Reference></wsse:RequestedTokenReference><wssc:Nonce>{nonce}</wssc:Nonce></wssc:DerivedKeyToken>"#
            )
        })
        .unwrap_or_default();
    let signature_method = match input.auth {
        RequestAuth::Rsa(_) => RSA_SHA256,
        RequestAuth::Hmac(_) => HMAC_SHA256,
    };
    let key_info = match input.auth {
        RequestAuth::Rsa(_) => String::new(),
        RequestAuth::Hmac(_) => r##"<KeyInfo><wsse:SecurityTokenReference><wsse:Reference URI="#SignKey"></wsse:Reference></wsse:SecurityTokenReference></KeyInfo>"##.to_string(),
    };
    let policy_reference = input
        .policy_uri
        .map(|uri| {
            format!(
                r#"<wsp:PolicyReference URI="{}"></wsp:PolicyReference>"#,
                xml_escape(uri)
            )
        })
        .unwrap_or_default();
    let references = format!(
        "{}{}{}",
        signature_reference("#RST0"),
        signature_reference("#Timestamp"),
        signature_reference("#PPAuthInfo")
    );
    format!(
        r#"{XML_HEADER}<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:ps="http://schemas.microsoft.com/Passport/SoapServices/PPCRL" xmlns:wsse="http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-secext-1.0.xsd" xmlns:saml="urn:oasis:names:tc:SAML:1.0:assertion" xmlns:wsp="http://schemas.xmlsoap.org/ws/2004/09/policy" xmlns:wsu="http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-utility-1.0.xsd" xmlns:wsa="http://www.w3.org/2005/08/addressing" xmlns:wssc="http://schemas.xmlsoap.org/ws/2005/02/sc" xmlns:wst="http://schemas.xmlsoap.org/ws/2005/02/trust"><s:Header><wsa:Action s:mustUnderstand="1">http://schemas.xmlsoap.org/ws/2005/02/trust/RST/Issue</wsa:Action><wsa:To s:mustUnderstand="1">https://login.live.com:443/RST2.srf</wsa:To><wsa:MessageID>{message_id}</wsa:MessageID><ps:AuthInfo xmlns:ps="http://schemas.microsoft.com/Passport/SoapServices/PPCRL" Id="PPAuthInfo"><ps:SSOFlags>{sso_flags}</ps:SSOFlags><ps:HostingApp>{hosting_app}</ps:HostingApp><ps:BinaryVersion>55</ps:BinaryVersion><ps:UIVersion>1</ps:UIVersion><ps:InlineUX>TokenBroker</ps:InlineUX><ps:IsAdmin>1</ps:IsAdmin><ps:Cookies></ps:Cookies><ps:RequestParams>AQAAAAIAAABsYwQAAAAxMDMz</ps:RequestParams><ps:WindowsClientString>b4d/QB7Zy5pjUAY9ByQ1echTyTITx6ZCErOEztuIVtw=</ps:WindowsClientString><ps:LicenseSignatureKeyVersion>2</ps:LicenseSignatureKeyVersion><ps:ClientCapabilities>1</ps:ClientCapabilities></ps:AuthInfo><wsse:Security>{username_token}{encrypted_data}{derived_key_token}<wsu:Timestamp wsu:Id="Timestamp"><wsu:Created>{created}</wsu:Created><wsu:Expires>{expires}</wsu:Expires></wsu:Timestamp><Signature xmlns="http://www.w3.org/2000/09/xmldsig#"><SignedInfo><CanonicalizationMethod Algorithm="{EXC_C14N}"></CanonicalizationMethod><SignatureMethod Algorithm="{signature_method}"></SignatureMethod>{references}</SignedInfo><SignatureValue></SignatureValue>{key_info}</Signature></wsse:Security></s:Header><s:Body><wst:RequestSecurityToken Id="RST0"><wst:RequestType>http://schemas.xmlsoap.org/ws/2005/02/trust/Issue</wst:RequestType><wsp:AppliesTo><wsa:EndpointReference><wsa:Address>{scope}</wsa:Address></wsa:EndpointReference></wsp:AppliesTo>{policy_reference}</wst:RequestSecurityToken></s:Body></s:Envelope>"#,
        message_id = now.timestamp(),
        sso_flags = xml_escape(input.sso_flags),
        hosting_app = xml_escape(input.hosting_app),
        scope = xml_escape(input.scope),
    )
}

fn derive_conversation_key(secret: &[u8], nonce: &[u8]) -> [u8; 32] {
    let mut material = Vec::with_capacity(4 + HMAC_KEY_LABEL.len() + 1 + nonce.len() + 4);
    material.extend_from_slice(&1u32.to_be_bytes());
    material.extend_from_slice(HMAC_KEY_LABEL.as_bytes());
    material.push(0);
    material.extend_from_slice(nonce);
    material.extend_from_slice(&256u32.to_be_bytes());
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(secret).expect("hmac key");
    mac.update(&material);
    mac.finalize().into_bytes().into()
}

fn sign_envelope(
    envelope: String,
    auth: RequestAuth<'_>,
    nonce: Option<&[u8]>,
) -> Result<String, AuthError> {
    let key = match auth {
        RequestAuth::Rsa(private_key) => {
            use rsa::pkcs8::EncodePrivateKey;
            let der = private_key
                .to_pkcs8_der()
                .map_err(|error| protocol_error(format!("无法编码设备 RSA 密钥：{error}")))?;
            bergshamra::KeyData::from_pkcs8_der(kryptering::KeyAlgorithm::Rsa, der.as_bytes())
                .map_err(|error| protocol_error(format!("无法加载设备 RSA 密钥：{error}")))?
        }
        RequestAuth::Hmac(secret) => {
            let nonce = nonce.ok_or_else(|| protocol_error("HMAC 签名缺少 nonce"))?;
            let derived = derive_conversation_key(secret, nonce);
            bergshamra::KeyData::from_symmetric_bytes(kryptering::KeyAlgorithm::Hmac, &derived)
                .map_err(|error| protocol_error(format!("无法加载 HMAC 密钥：{error}")))?
        }
    };
    let mut keys = bergshamra::KeysManager::new();
    keys.add_key(bergshamra::Key::new(key, bergshamra::KeyUsage::Sign));
    let context = bergshamra::DsigContext::new(keys).with_strict_verification(false);
    let canonical = bergshamra::c14n::canonicalize(
        &envelope,
        bergshamra_c14n::C14nMode::Exclusive,
        None,
        &[] as &[&str],
    )
    .map_err(|error| protocol_error(format!("Xbox 请求 XML 规范化失败：{error}")))?;
    let canonical = std::str::from_utf8(&canonical)
        .map_err(|error| protocol_error(format!("Xbox 请求 XML 不是 UTF-8：{error}")))?;
    bergshamra::sign(&context, canonical)
        .map_err(|error| protocol_error(format!("Xbox 请求签名失败：{error}")))
}

fn derive_hmac_secret(proof_secret_b64: &str) -> Result<[u8; 32], AuthError> {
    let raw = BASE64_STANDARD
        .decode(proof_secret_b64)
        .map_err(|error| protocol_error(format!("设备 proof token 不是有效 Base64：{error}")))?;
    let state = HmacState::parse(&raw)
        .ok_or_else(|| protocol_error("设备 proof token 的 CLEP 状态格式不受支持"))?;
    Ok(state.secret())
}

enum IssuedToken {
    Legacy(LegacyDeviceToken),
    Compact(String),
}

fn extract_nonces(header: &Element) -> Vec<(String, Vec<u8>)> {
    let mut tokens = Vec::new();
    descendants(header, "DerivedKeyToken", &mut tokens);
    let mut nonces = Vec::new();
    for token in tokens {
        let id = token.attributes.get("Id").cloned().unwrap_or_default();
        if let Some(nonce_el) = child(token, "Nonce") {
            if let Ok(nonce) = BASE64_STANDARD.decode(trimmed_text(nonce_el)) {
                nonces.push((id, nonce));
            }
        }
    }
    nonces
}

fn body_nonce_id(encrypted_body: &Element) -> Option<String> {
    let mut references = Vec::new();
    descendants(encrypted_body, "Reference", &mut references);
    for reference in references {
        if let Some(uri) = reference.attributes.get("URI") {
            if let Some(id) = uri.strip_prefix('#') {
                return Some(id.to_string());
            }
        }
    }
    None
}

fn decrypt_soap_body(
    encrypted_body: &Element,
    header: &Element,
    clep_secret: &[u8; 32],
) -> Result<Element, AuthError> {
    let nonces = extract_nonces(header);
    let selected = body_nonce_id(encrypted_body)
        .and_then(|id| {
            nonces
                .iter()
                .find(|(candidate, _)| *candidate == id)
                .cloned()
        })
        .or_else(|| nonces.into_iter().next())
        .ok_or_else(|| protocol_error("加密的 Xbox 响应缺少 DerivedKeyToken nonce"))?;
    let key = derive_conversation_key(clep_secret, &selected.1);
    let cipher_value = find_descendant(encrypted_body, "CipherValue")
        .map(trimmed_text)
        .ok_or_else(|| protocol_error("加密的 Xbox 响应缺少 CipherValue"))?;
    let cipher_bytes = BASE64_STANDARD
        .decode(cipher_value.trim())
        .map_err(|error| protocol_error(format!("Xbox 响应密文不是有效 Base64：{error}")))?;
    if cipher_bytes.len() < 32 || (cipher_bytes.len() - 16) % 16 != 0 {
        return Err(protocol_error("Xbox 响应密文长度无效"));
    }
    let (iv, ciphertext) = cipher_bytes.split_at(16);
    let iv: [u8; 16] = iv.try_into().expect("iv length");
    let mut output = vec![0u8; ciphertext.len()];
    use aes09::cipher::block_padding::Pkcs7;
    use aes09::cipher::{BlockModeDecrypt, KeyIvInit};
    let decryptor = cbc::Decryptor::<aes09::Aes256>::new((&key).into(), (&iv).into());
    let plaintext = decryptor
        .decrypt_padded_b2b::<Pkcs7>(ciphertext, &mut output)
        .map_err(|_| protocol_error("无法解密 Xbox 响应密文"))?;
    let text = std::str::from_utf8(plaintext)
        .map_err(|error| protocol_error(format!("解密后的 Xbox 响应不是 UTF-8：{error}")))?;
    parse_xml(text)
}

fn find_token_response<'a>(payload: &'a Element) -> Result<&'a Element, AuthError> {
    if payload.name == "RequestSecurityTokenResponse" {
        return Ok(payload);
    }
    if payload.name == "RequestSecurityTokenResponseCollection"
        || payload.name == "RequestMultipleSecurityTokensResponse"
    {
        return child(payload, "RequestSecurityTokenResponse")
            .ok_or_else(|| protocol_error("Xbox 响应集合为空"));
    }
    Err(protocol_error(format!(
        "Xbox RST2 返回了意外的响应类型：{}",
        payload.name
    )))
}

fn parse_issued_token(payload: &Element) -> Result<IssuedToken, AuthError> {
    let response = find_token_response(payload)?;
    let token_type = child(response, "TokenType")
        .map(trimmed_text)
        .unwrap_or_default();
    let requested = child(response, "RequestedSecurityToken")
        .ok_or_else(|| protocol_error("Xbox RST2 响应缺少 RequestedSecurityToken"))?;
    if let Some(binary) = child(requested, "BinarySecurityToken")
        .or_else(|| find_descendant(requested, "BinarySecurityToken"))
    {
        let token = trimmed_text(binary);
        if token.is_empty() {
            return Err(protocol_error("Xbox RST2 返回了空令牌"));
        }
        return Ok(IssuedToken::Compact(token));
    }
    if let Some(encrypted) =
        child(requested, "EncryptedData").or_else(|| find_descendant(requested, "EncryptedData"))
    {
        if !token_type.is_empty() && token_type != "urn:passport:legacy" {
            return Err(protocol_error("Xbox RST2 返回了不支持的 token 类型"));
        }
        let token_xml = serialize_element(encrypted)?;
        let proof_secret_b64 = child(response, "RequestedProofToken")
            .and_then(|proof| {
                child(proof, "BinarySecret").or_else(|| find_descendant(proof, "BinarySecret"))
            })
            .map(trimmed_text)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| protocol_error("Xbox RST2 响应缺少 BinarySecret"))?;
        let expires = child(response, "Lifetime")
            .and_then(|lifetime| {
                child(lifetime, "Expires").or_else(|| find_descendant(lifetime, "Expires"))
            })
            .map(trimmed_text)
            .filter(|value| !value.is_empty())
            .unwrap_or_default();
        return Ok(IssuedToken::Legacy(LegacyDeviceToken {
            token_xml,
            proof_secret_b64,
            expires,
        }));
    }
    Err(protocol_error("Xbox RST2 响应没有可用 token"))
}

async fn post_rst(
    client: &reqwest::Client,
    signed_xml: String,
    stage: &'static str,
) -> Result<Element, AuthError> {
    let response = client
        .post(RST_ENDPOINT)
        .header("User-Agent", LIVE_USER_AGENT)
        .header("Content-Type", "application/soap+xml")
        .body(signed_xml)
        .send()
        .await
        .map_err(AuthError::Http)?;
    let status = response.status();
    let text = response.text().await.map_err(AuthError::Http)?;
    if !status.is_success() {
        return Err(AuthError::XboxService {
            stage,
            status: status.as_u16(),
            error_code: None,
        });
    }
    parse_xml(&text)
}

fn extract_payload(
    envelope: &Element,
    clep_secret: Option<&[u8; 32]>,
) -> Result<Element, AuthError> {
    let header =
        child(envelope, "Header").ok_or_else(|| protocol_error("Xbox SOAP 响应缺少 Header"))?;
    let body = child(envelope, "Body").ok_or_else(|| protocol_error("Xbox SOAP 响应缺少 Body"))?;
    let payload = body
        .children
        .iter()
        .find_map(|node| match node {
            XMLNode::Element(element) => Some(element),
            _ => None,
        })
        .ok_or_else(|| protocol_error("Xbox SOAP 响应 Body 为空"))?;
    match payload.name.as_str() {
        "Fault" => Err(protocol_error("Xbox RST2 返回故障")),
        "EncryptedData" => {
            let secret = clep_secret.ok_or_else(|| protocol_error("响应需要密钥但当前流程没有"))?;
            decrypt_soap_body(payload, header, secret)
        }
        _ => Ok(payload.clone()),
    }
}

/// Registers a fresh device and returns the initial legacy device token.
pub(super) async fn authenticate_device(
    client: &reqwest::Client,
    username: &str,
    rsa_key: &rsa::PrivateKey,
) -> Result<LegacyDeviceToken, AuthError> {
    let envelope = build_rst_envelope(&EnvelopeInput {
        hosting_app: DEVICE_AUTH_HOSTING_APP,
        sso_flags: "",
        username: Some(username),
        encrypted_token_xml: None,
        derived_nonce: None,
        scope: DEVICE_AUTH_SCOPE,
        policy_uri: None,
        auth: RequestAuth::Rsa(rsa_key),
    });
    let signed = sign_envelope(envelope, RequestAuth::Rsa(rsa_key), None)?;
    let envelope = post_rst(client, signed, "device-authenticate").await?;
    let payload = extract_payload(&envelope, None)?;
    match parse_issued_token(&payload)? {
        IssuedToken::Legacy(token) => Ok(token),
        IssuedToken::Compact(_) => Err(protocol_error(
            "设备认证返回了 compact token 而非 legacy token",
        )),
    }
}

/// Exchanges a legacy device token for a compact/delegated RPS device ticket.
pub(super) async fn exchange_device_ticket(
    client: &reqwest::Client,
    token: &LegacyDeviceToken,
) -> Result<String, AuthError> {
    let clep_secret = derive_hmac_secret(&token.proof_secret_b64)?;
    let nonce_bytes: [u8; 32] = rand::random();
    let nonce_b64 = BASE64_STANDARD.encode(nonce_bytes);
    let envelope = build_rst_envelope(&EnvelopeInput {
        hosting_app: TOKEN_EXCHANGE_HOSTING_APP,
        sso_flags: "SsoRestr",
        username: None,
        encrypted_token_xml: Some(&token.token_xml),
        derived_nonce: Some(&nonce_b64),
        scope: DEVICE_TOKEN_SCOPE,
        policy_uri: Some(TOKEN_BROKER_POLICY),
        auth: RequestAuth::Hmac(&clep_secret),
    });
    let signed = sign_envelope(
        envelope,
        RequestAuth::Hmac(&clep_secret),
        Some(&nonce_bytes),
    )?;
    let envelope = post_rst(client, signed, "device-token-exchange").await?;
    let payload = extract_payload(&envelope, Some(&clep_secret))?;
    match parse_issued_token(&payload)? {
        IssuedToken::Compact(value) => Ok(value),
        IssuedToken::Legacy(_) => Err(protocol_error("设备令牌交换返回了 legacy token")),
    }
}
