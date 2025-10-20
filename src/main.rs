use geo_types::{Point, coord};
use gpx::{Gpx, GpxVersion, Track, TrackSegment, Waypoint, read};
use meshtastic::api::StreamApi;
use meshtastic::protobufs::{NodeInfo, PortNum, Position, User, from_radio::PayloadVariant};
use meshtastic::types::NodeId;
use meshtastic::{Message, utils};
use std::{
    collections::HashMap,
    fs::File,
    io::{BufReader, BufWriter},
};
use time::OffsetDateTime;

type Error = Box<dyn std::error::Error>;

#[tokio::main]
async fn main() -> Result<(), Error> {
    let stream_api = StreamApi::new();

    let available_ports = utils::stream::available_serial_ports()?;
    println!(
        "Available ports: {:?} connecting to the first one",
        available_ports
    );
    let entered_port = available_ports[0].clone();

    let serial_stream = utils::stream::build_serial_stream(entered_port, None, None, None)?;
    let (mut decoded_listener, stream_api) = stream_api.connect(serial_stream).await;

    let config_id = utils::generate_rand_id();
    let stream_api = stream_api.configure(config_id).await?;

    let mut meshnode = MeshNode::new();

    // This loop can be broken with ctrl+c, or by unpowering the radio.
    while let Some(decoded) = decoded_listener.recv().await {
        if let Some(ref plv) = decoded.payload_variant {
            meshnode.payload_received(plv)?;
        } else {
            println!("  ignored (plv) -> {:?}", decoded);
        }
    }

    // Note that in this specific example, this will only be called when
    // the radio is disconnected, as the above loop will never exit.
    // Typically you would allow the user to manually kill the loop,
    // for example with tokio::select!.
    let _stream_api = stream_api.disconnect().await?;

    Ok(())
}

struct MeshNode {
    peers: HashMap<u32, User>,
}

impl MeshNode {
    pub fn new() -> Self {
        Self {
            peers: HashMap::new(),
        }
    }

    pub fn payload_received(&mut self, plv: &PayloadVariant) -> Result<(), Error> {
        match plv {
            PayloadVariant::NodeInfo(nodeinfo) => {
                if let Some(user) = &nodeinfo.user {
                    self.peers.insert(nodeinfo.num, user.clone());
                    if let Some(pos) = nodeinfo.position {
                        self.position_received(&user, &pos)?;
                    }
                }
            }
            PayloadVariant::Packet(mpacket) => {
                let from = NodeId::new(mpacket.from);

                if let Some(plv) = &mpacket.payload_variant {
                    if let meshtastic::protobufs::mesh_packet::PayloadVariant::Decoded(mdecoded) =
                        plv
                    {
                        let portnum = PortNum::try_from(mdecoded.portnum)?;
                        match portnum {
                            PortNum::NodeinfoApp => {
                                let user = User::decode(mdecoded.payload.as_slice())?;
                                self.peers.insert(mpacket.from, user);
                            }
                            PortNum::PositionApp => {
                                let pos = Position::decode(mdecoded.payload.as_slice())?;
                                if let Some(user) = self.peers.get(&mpacket.from) {
                                    self.position_received(&user, &pos)?;
                                } else {
                                    println!(
                                        "user {} nor found for position: -> {:?}",
                                        mpacket.from, pos
                                    );
                                }
                            }
                            PortNum::TelemetryApp => println!("  ignoring TelemetryApp"),
                            _ => println!("  ignoring MeshPacket  {:?}", portnum),
                        }
                    }
                } else {
                    println!("  ignoring MeshPacket");
                }
            }
            PayloadVariant::FileInfo(_fileinfo) => println!("  ignoring FileInfo"),
            PayloadVariant::MyInfo(_myinfo) => println!("  ignoring MyNodeInfo"),
            PayloadVariant::Config(_config) => println!("  ignoring Config"),
            PayloadVariant::ConfigCompleteId(_config) => println!("  ignoring ConfigComplete"),
            PayloadVariant::LogRecord(_log) => println!("  ignoring LogRecord"),
            _ => println!("  ignored (plv) -> {:?}", plv),
        }
        Ok(())
    }

    fn position_received(&self, user: &User, pos: &Position) -> Result<(), Error> {
        #[allow(deprecated)]
        let tracksdir = std::env::home_dir()
            .unwrap()
            .join(".local/share/meshtastic/tracks");
        if !tracksdir.exists() {
            std::fs::create_dir_all(&tracksdir)?;
        }
        let today = chrono::offset::Local::now()
            .date_naive()
            .format("%Y-%m-%d")
            .to_string();

        if let Some(trp) = Self::convert_trackpoint(pos)? {
            println!("{:?} -> {}", trp.point(), user.long_name);
            let longuser = user
                .long_name
                .chars()
                .map(|c| if c.is_alphanumeric() { c } else { '_' })
                .collect::<String>();
            let filename = format!("{}_{}_{}.gpx", user.id, today, longuser);
            let filename = tracksdir.join(filename);

            let mut gpx = if filename.exists() {
                let file = File::open(&filename)?;
                let reader = BufReader::new(file);
                read(reader)?
            } else {
                let track_segment = TrackSegment { points: vec![] };
                let track = Track {
                    name: Some(longuser),
                    comment: None,
                    description: Some("Track from meshtastic".into()),
                    source: Some("https://meshtastic.org".into()),
                    links: vec![],
                    type_: None,
                    number: None,
                    segments: vec![track_segment],
                };
                Gpx {
                    version: GpxVersion::Gpx11,
                    creator: Some("meshtrack".into()),
                    metadata: None,
                    waypoints: vec![],
                    tracks: vec![track],
                    routes: vec![],
                }
            };

            gpx.tracks[0].segments[0].points.push(trp);

            let gpx_file = File::create(&filename).unwrap();
            let buf = BufWriter::new(gpx_file);
            gpx::write(&gpx, buf).unwrap();
        }

        Ok(())
    }

    fn convert_trackpoint(pos: &Position) -> Result<Option<Waypoint>, Error> {
        if let Some(lon) = pos.longitude_i {
            if let Some(lat) = pos.latitude_i {
                let lon = lon as f64 * 1e-7;
                let lat = lat as f64 * 1e-7;

                let geo_coord = coord! { x: lon, y: lat };
                let geo_point: Point = geo_coord.into();
                let mut wp = Waypoint::new(geo_point);

                let utime = std::cmp::max(pos.time, pos.timestamp);
                let odt = OffsetDateTime::from_unix_timestamp(utime.into())?;
                let ti = gpx::Time::from(odt);
                wp.time = Some(ti);

                if let Some(speed) = pos.ground_speed {
                    wp.speed = Some(speed.into());
                }

                return Ok(Some(wp));
            }
        }

        Ok(None)
    }
}
