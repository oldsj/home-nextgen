//! A Cast receiver signs its own certificate. The address is all we have for its identity.
//! Still check that the peer signs the handshake with the key in that certificate.

use std::{net::SocketAddr, sync::Arc, time::Duration};

use tokio::{net::TcpStream, time::timeout};
use tokio_rustls::{
    TlsConnector,
    client::TlsStream,
    rustls::{
        ClientConfig, DigitallySignedStruct, Error, SignatureScheme,
        client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
        crypto::{self, WebPkiSupportedAlgorithms, aws_lc_rs},
        pki_types::{CertificateDer, ServerName, UnixTime},
    },
};

use super::Why;

pub(super) async fn connect(
    address: SocketAddr,
    within: Duration,
) -> Result<TlsStream<TcpStream>, Why> {
    // Neither the verifier nor a connector with it can leave this function.
    #[derive(Debug)]
    struct Receiver(WebPkiSupportedAlgorithms);

    impl ServerCertVerifier for Receiver {
        fn verify_server_cert(
            &self,
            _: &CertificateDer<'_>,
            _: &[CertificateDer<'_>],
            _: &ServerName<'_>,
            _: &[u8],
            _: UnixTime,
        ) -> Result<ServerCertVerified, Error> {
            Ok(ServerCertVerified::assertion())
        }

        fn verify_tls12_signature(
            &self,
            msg: &[u8],
            cert: &CertificateDer<'_>,
            sig: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            crypto::verify_tls12_signature(msg, cert, sig, &self.0)
        }

        fn verify_tls13_signature(
            &self,
            msg: &[u8],
            cert: &CertificateDer<'_>,
            sig: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            crypto::verify_tls13_signature(msg, cert, sig, &self.0)
        }

        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            self.0.supported_schemes()
        }
    }

    let provider = aws_lc_rs::default_provider();
    let verifier = Receiver(provider.signature_verification_algorithms);
    let config = ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .map_err(|_| Why::Odd)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    let stream = timeout(within, TcpStream::connect(address))
        .await
        .map_err(|_| Why::Unreachable)?
        .map_err(|_| Why::Unreachable)?;
    let connector = TlsConnector::from(Arc::new(config));
    timeout(within, connector.connect(address.ip().into(), stream))
        .await
        .map_err(|_| Why::Silent)?
        .map_err(|_| Why::Unreachable)
}
