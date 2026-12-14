//! Identidade de cada máquina e o TLS entre elas.
//!
//! Cada lado tem um certificado próprio, autoassinado, criado na primeira execução. Não há CA:
//! os dois lados se apresentam (TLS 1.3 com certificado de cliente) e cada um confere a
//! impressão digital (SHA-256 do certificado) do outro contra o que guardou no pareamento.
//!
//! Pareamento: o código de 6 dígitos sai das impressões dos dois certificados. Um intermediário
//! teria certificados próprios, então os códigos mostrados nas duas telas não bateriam.

use std::{path::Path, sync::Arc};

use anyhow::{Context, Result};
use rustls::{
    DigitallySignedStruct, DistinguishedName, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{CryptoProvider, WebPkiSupportedAlgorithms},
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime},
    server::danger::{ClientCertVerified, ClientCertVerifier},
};
use sha2::{Digest, Sha256};

pub struct Identity {
    pub cert: CertificateDer<'static>,
    key: Vec<u8>,
}

impl Identity {
    /// Lê o certificado da pasta de dados ou cria um novo.
    pub fn load_or_create(dir: &Path) -> Result<Self> {
        let cert_path = dir.join("identity.crt.der");
        let key_path = dir.join("identity.key.der");
        if let (Ok(cert), Ok(key)) = (std::fs::read(&cert_path), std::fs::read(&key_path)) {
            return Ok(Self {
                cert: CertificateDer::from(cert),
                key,
            });
        }
        let id = Self::generate()?;
        write_private(&key_path, &id.key)?;
        std::fs::write(&cert_path, id.cert.as_ref())?;
        tracing::info!(fingerprint = %short(&id.fingerprint()), "certificado novo criado");
        Ok(id)
    }

    pub fn generate() -> Result<Self> {
        let generated = rcgen::generate_simple_self_signed(vec!["crab".to_owned()])?;
        Ok(Self {
            cert: generated.cert.der().clone(),
            key: generated.signing_key.serialize_der(),
        })
    }

    pub fn fingerprint(&self) -> String {
        fingerprint(&self.cert)
    }

    fn key(&self) -> PrivateKeyDer<'static> {
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key.clone()))
    }

    pub fn server_config(&self) -> Result<Arc<rustls::ServerConfig>> {
        let provider = provider();
        let config = rustls::ServerConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_client_cert_verifier(Arc::new(AnyCert::new(&provider)))
            .with_single_cert(vec![self.cert.clone()], self.key())?;
        Ok(Arc::new(config))
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))] // usado pelo cliente
    pub fn client_config(&self) -> Result<Arc<rustls::ClientConfig>> {
        let provider = provider();
        let config = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AnyCert::new(&provider)))
            .with_client_auth_cert(vec![self.cert.clone()], self.key())?;
        Ok(Arc::new(config))
    }
}

/// O nome usado no SNI. O certificado não é conferido pelo nome, só pela impressão digital.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))] // usado pelo cliente
pub fn server_name() -> ServerName<'static> {
    ServerName::try_from("crab").expect("nome fixo válido")
}

/// `ring` compila em qualquer lugar sem cmake/nasm. O aviso de obsoleto é só pela falta de
/// troca de chaves pós-quântica, que não pesa para tráfego de LAN.
#[allow(deprecated)]
pub fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    #[cfg(unix)]
    {
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .with_context(|| format!("{}", path.display()))?;
        f.write_all(data)?;
    }
    #[cfg(not(unix))]
    std::fs::write(path, data).with_context(|| format!("{}", path.display()))?;
    Ok(())
}

pub fn fingerprint(cert: &CertificateDer<'_>) -> String {
    hex(&Sha256::digest(cert.as_ref()))
}

/// O começo da impressão digital, para log e tela.
pub fn short(fingerprint: &str) -> &str {
    &fingerprint[..fingerprint.len().min(16)]
}

/// Impressão digital do certificado que o outro lado apresentou.
pub fn peer_fingerprint(conn: &rustls::CommonState) -> Result<String> {
    let cert = conn
        .peer_certificates()
        .and_then(|c| c.first())
        .context("o outro lado não apresentou certificado")?;
    Ok(fingerprint(cert))
}

/// O código de pareamento, igual nos dois lados: `"123 456"`.
pub fn pairing_code(server_fp: &str, client_fp: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"crab-pair\0");
    h.update(server_fp.as_bytes());
    h.update(b"\0");
    h.update(client_fp.as_bytes());
    let d = h.finalize();
    let n = u32::from_be_bytes([d[0], d[1], d[2], d[3]]) % 1_000_000;
    format!("{:03} {:03}", n / 1000, n % 1000)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Aceita qualquer certificado, mas confere as assinaturas do handshake: o outro lado prova
/// que tem a chave. Quem decide se confia é quem chama, pela impressão digital.
#[derive(Debug)]
struct AnyCert {
    algorithms: WebPkiSupportedAlgorithms,
}

impl AnyCert {
    fn new(provider: &CryptoProvider) -> Self {
        Self {
            algorithms: provider.signature_verification_algorithms,
        }
    }
}

impl ServerCertVerifier for AnyCert {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

impl ClientCertVerifier for AnyCert {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn codigo_igual_nos_dois_lados_e_muda_com_a_chave() {
        let a = pairing_code("aa", "bb");
        assert_eq!(a, pairing_code("aa", "bb"));
        assert_ne!(a, pairing_code("aa", "bc"));
        assert_eq!(a.len(), 7);
    }

    #[tokio::test]
    async fn handshake_mutuo_ve_as_duas_impressoes() {
        let server_id = Identity::generate().unwrap();
        let client_id = Identity::generate().unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(server_id.server_config().unwrap());
        let connector = tokio_rustls::TlsConnector::from(client_id.client_config().unwrap());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut tls = acceptor.accept(tcp).await.unwrap();
            let fp = peer_fingerprint(tls.get_ref().1).unwrap();
            let mut buf = [0u8; 2];
            tls.read_exact(&mut buf).await.unwrap();
            assert_eq!(&buf, b"oi");
            fp
        });

        let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
        let mut tls = connector.connect(server_name(), tcp).await.unwrap();
        assert_eq!(
            peer_fingerprint(tls.get_ref().1).unwrap(),
            server_id.fingerprint()
        );
        tls.write_all(b"oi").await.unwrap();
        tls.flush().await.unwrap();

        assert_eq!(server.await.unwrap(), client_id.fingerprint());
    }
}
