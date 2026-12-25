<?php
/**
 * Pages arrive one by one in a staging folder and move to their own folder once
 * the chapter is made.
 */

defined( 'ABSPATH' ) || exit;

const KDX_TYPES = array(
	'image/jpeg' => 'jpg',
	'image/png'  => 'png',
	'image/webp' => 'webp',
);
const KDX_URL_SECONDS     = 3600;
const KDX_STAGING_SECONDS = 172800;

/** `$path` below this plugin's folder in uploads, as a file path and an address. */
function kdx_place( $path ) {
	$uploads = wp_upload_dir( null, false );
	if ( ! empty( $uploads['error'] ) ) {
		throw new KDX_Error( 500, 'Folder uploads di situs ini tidak bisa ditulisi. Hubungi adminnya.' );
	}
	return array(
		'file' => $uploads['basedir'] . '/komikdex/' . $path,
		'url'  => set_url_scheme( $uploads['baseurl'], kdx_scheme() ) . '/komikdex/' . $path,
	);
}

function kdx_make_dir( $dir ) {
	if ( ! wp_mkdir_p( $dir ) ) {
		throw new KDX_Error( 500, 'Gagal membuat folder di uploads. Cek izin folder dan ruang hostingnya.' );
	}
	if ( ! file_exists( $dir . '/index.html' ) ) {
		// Hides the list of files on servers that would show it.
		@file_put_contents( $dir . '/index.html', '' ); // phpcs:ignore
	}
}

/** Bytes a single page may have here; the app keeps its pages below this. */
function kdx_max_page_bytes() {
	$limit = wp_convert_hr_to_bytes( ini_get( 'post_max_size' ) );
	return $limit > 0 ? min( 8000000, $limit ) : 8000000;
}

function kdx_rules() {
	$max   = kdx_max_page_bytes();
	$rules = array(
		'formats'          => array(
			'compressed'   => array( 'image/webp' ),
			'uncompressed' => array_keys( KDX_TYPES ),
		),
		'maxBytes'         => array(
			'compressed'   => min( 3000000, $max ),
			'uncompressed' => $max,
		),
		'maxAspectRatio'   => 2,
		'sliceHeightRatio' => 4 / 3,
		'minWidth'         => 300,
		'maxWidth'         => 2500,
		'maxPixels'        => 12500000,
		'webpQuality'      => 82,
	);
	return array( 'version' => 'wp-' . substr( md5( wp_json_encode( $rules ) ), 0, 12 ) ) + $rules;
}

function kdx_sign( $key, $size, $until ) {
	return hash_hmac( 'sha256', "$key|$size|$until", wp_salt( 'secure_auth' ) . 'komikdex-page' );
}

/** One address per page, good for that page alone and without the token. */
function kdx_presign( $files ) {
	if ( ! is_array( $files ) || ! $files || count( $files ) > 100 ) {
		throw new KDX_Error( 400, 'Daftar halaman tidak valid.' );
	}
	$until  = time() + KDX_URL_SECONDS;
	$result = array();
	foreach ( $files as $file ) {
		$type = isset( $file['contentType'] ) ? $file['contentType'] : '';
		$size = isset( $file['size'] ) ? (int) $file['size'] : 0;
		if ( ! is_string( $type ) || ! isset( KDX_TYPES[ $type ] ) || $size < 1 || $size > kdx_max_page_bytes() ) {
			throw new KDX_Error( 400, 'Ada halaman dengan format atau ukuran yang tidak didukung.' );
		}
		$key      = get_current_user_id() . '-' . bin2hex( random_bytes( 16 ) ) . '.' . KDX_TYPES[ $type ];
		$result[] = array(
			'key' => $key,
			'url' => kdx_api_url(
				'page',
				array(
					'key'   => $key,
					'size'  => $size,
					'until' => $until,
					'sig'   => kdx_sign( $key, $size, $until ),
				)
			),
		);
	}
	return $result;
}

/** Takes the body of the request as the page the address was made for. */
function kdx_receive_page( $query ) {
	$key   = kdx_text( $query, 'key' );
	$size  = (int) kdx_text( $query, 'size' );
	$until = (int) kdx_text( $query, 'until' );
	if ( ! hash_equals( kdx_sign( $key, $size, $until ), kdx_text( $query, 'sig' ) ) || $until < time() ) {
		throw new KDX_Error( 403, 'Alamat unggahan sudah kedaluwarsa.' );
	}
	$place = kdx_place( 'staging/' . $key );
	kdx_make_dir( dirname( $place['file'] ) );
	$part = $place['file'] . '.' . bin2hex( random_bytes( 4 ) ) . '.part';
	$in   = fopen( 'php://input', 'rb' );
	$out  = fopen( $part, 'wb' );
	$got  = $in && $out ? stream_copy_to_stream( $in, $out, $size + 1 ) : false;
	$done = $out && fclose( $out );
	if ( $got !== $size || ! $done ) {
		@unlink( $part ); // phpcs:ignore
		// Worth another try: a full disk or a body that was cut short.
		throw new KDX_Error( 500, 'Halaman tidak diterima utuh.' );
	}
	$info = @getimagesize( $part ); // phpcs:ignore
	if ( ! $info || ! isset( KDX_TYPES[ $info['mime'] ] ) || KDX_TYPES[ $info['mime'] ] !== pathinfo( $key, PATHINFO_EXTENSION ) ) {
		unlink( $part );
		throw new KDX_Error( 400, 'File ini bukan gambar yang valid.' );
	}
	if ( ! rename( $part, $place['file'] ) ) {
		unlink( $part );
		throw new KDX_Error( 500, 'Halaman gagal disimpan.' );
	}
	return array( 'size' => $size );
}

/** The staged files of these keys, all uploaded by the current user. */
function kdx_staged( $keys ) {
	if ( ! is_array( $keys ) || ! $keys || count( $keys ) > 1000 || count( array_unique( $keys, SORT_REGULAR ) ) !== count( $keys ) ) {
		throw new KDX_Error( 400, 'Daftar halaman tidak valid.' );
	}
	$pages = array();
	foreach ( $keys as $key ) {
		if ( ! is_string( $key ) || ! preg_match( '/^(\d+)-[0-9a-f]{32}\.(jpg|png|webp)$/D', $key, $match ) || (int) $match[1] !== get_current_user_id() ) {
			throw new KDX_Error( 400, 'Daftar halaman tidak valid.' );
		}
		$file = kdx_place( 'staging/' . $key )['file'];
		$info = is_file( $file ) ? getimagesize( $file ) : false;
		if ( ! $info ) {
			throw new KDX_Error( 400, 'Sebagian halaman sudah tidak ada di situs. Unggah ulang chapternya.' );
		}
		$pages[] = array(
			'file'      => $file,
			'extension' => $match[2],
			'width'     => $info[0],
			'height'    => $info[1],
		);
	}
	return $pages;
}

/** Moves the pages to `$folder` and adds their addresses. */
function kdx_keep_pages( $pages, $folder ) {
	$place = kdx_place( $folder );
	kdx_make_dir( $place['file'] );
	foreach ( $pages as $index => $page ) {
		$name = sprintf( '%03d.%s', $index + 1, $page['extension'] );
		// Copied, so that the pages are still staged when making the chapter fails.
		if ( ! copy( $page['file'], $place['file'] . '/' . $name ) ) {
			kdx_delete_folder( $folder );
			throw new KDX_Error( 500, 'Gagal menyimpan halaman. Cek ruang hostingnya, lalu coba lagi.' );
		}
		$pages[ $index ]['url'] = $place['url'] . '/' . $name;
	}
	return $pages;
}

/** Only ever a folder that `kdx_keep_pages` made. */
function kdx_delete_folder( $folder ) {
	if ( ! preg_match( '#^manga/[a-z0-9%_-]+/[a-z0-9._-]+$#D', $folder ) || false !== strpos( $folder, '..' ) ) {
		return;
	}
	$dir = kdx_place( $folder )['file'];
	if ( is_link( $dir ) || ! is_dir( $dir ) ) {
		return;
	}
	foreach ( scandir( $dir ) as $name ) {
		if ( preg_match( '/^(\d+\.(jpg|png|webp)|index\.html)$/D', $name ) ) {
			unlink( "$dir/$name" );
		}
	}
	@rmdir( $dir ); // phpcs:ignore
}

function kdx_sweep_staging() {
	$dir = kdx_place( 'staging' )['file'];
	if ( ! is_dir( $dir ) ) {
		return;
	}
	foreach ( scandir( $dir ) as $name ) {
		$file = "$dir/$name";
		if ( preg_match( '/^\d+-[0-9a-f]{32}\./', $name ) && filemtime( $file ) < time() - KDX_STAGING_SECONDS ) {
			unlink( $file );
		}
	}
}
