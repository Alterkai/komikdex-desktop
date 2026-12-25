<?php
/**
 * The page in wp-admin: approving the app, the connected computers, and what
 * the plugin sees of the theme.
 */

defined( 'ABSPATH' ) || exit;

add_action(
	'admin_menu',
	function () {
		add_menu_page( 'KomikDex', 'KomikDex', 'publish_posts', 'komikdex', 'kdx_show_page', 'dashicons-upload', 58 );
	}
);

add_action( 'admin_post_kdx_decide', 'kdx_decide' );
add_action( 'admin_post_kdx_disconnect', 'kdx_disconnect' );
add_action( 'admin_post_kdx_settings', 'kdx_save_settings' );

function kdx_check_form( $action, $allowed ) {
	check_admin_referer( $action );
	if ( ! $allowed ) {
		wp_die( 'Akunmu tidak punya izin untuk ini.', '', array( 'response' => 403 ) );
	}
}

function kdx_back( $message ) {
	wp_safe_redirect( admin_url( 'admin.php?page=komikdex&pesan=' . $message ) );
	exit;
}

function kdx_decide() {
	global $wpdb;
	kdx_check_form( 'kdx_decide', kdx_may_upload( wp_get_current_user() ) );
	$login = kdx_find_login( kdx_text( wp_unslash( $_POST ), 'kode' ) );
	if ( ! $login ) {
		kdx_back( 'kedaluwarsa' );
	}
	$allow = isset( $_POST['izinkan'] );
	$wpdb->update(
		kdx_table( 'logins' ),
		$allow ? array( 'user_id' => get_current_user_id() ) : array( 'denied' => 1 ),
		array(
			'id'      => $login->id,
			'user_id' => 0,
			'denied'  => 0,
		)
	);
	kdx_back( $allow ? 'terhubung' : 'ditolak' );
}

function kdx_disconnect() {
	global $wpdb;
	kdx_check_form( 'kdx_disconnect', current_user_can( 'publish_posts' ) );
	$where = array( 'id' => (int) kdx_text( $_POST, 'id' ) );
	if ( ! current_user_can( 'manage_options' ) ) {
		$where['user_id'] = get_current_user_id();
	}
	$wpdb->delete( kdx_table( 'tokens' ), $where );
	kdx_back( 'diputus' );
}

function kdx_save_settings() {
	kdx_check_form( 'kdx_settings', current_user_can( 'manage_options' ) );
	$pattern = sanitize_text_field( kdx_text( wp_unslash( $_POST ), 'judul' ) );
	if ( false === strpos( $pattern, '{nomor}' ) ) {
		kdx_back( 'judul' );
	}
	update_option( 'kdx_title', $pattern );
	kdx_back( 'tersimpan' );
}

function kdx_form( $action ) {
	printf( '<form method="post" action="%s"><input type="hidden" name="action" value="%s">', esc_url( admin_url( 'admin-post.php' ) ), esc_attr( $action ) );
	wp_nonce_field( $action );
}

function kdx_show_page() {
	$messages = array(
		'terhubung'   => array( 'success', 'Aplikasi terhubung. Kembali ke KomikDex Desktop, lalu lanjutkan di sana.' ),
		'ditolak'     => array( 'info', 'Permintaannya ditolak. Tidak ada yang terhubung.' ),
		'kedaluwarsa' => array( 'error', 'Kode itu tidak ditemukan atau sudah kedaluwarsa. Mulai lagi dari aplikasinya.' ),
		'diputus'     => array( 'success', 'Komputer itu sudah diputus.' ),
		'judul'       => array( 'error', 'Format judul harus memuat {nomor}.' ),
		'tersimpan'   => array( 'success', 'Pengaturan disimpan.' ),
	);
	$query    = wp_unslash( $_GET ); // phpcs:ignore
	$message  = kdx_text( $query, 'pesan' );
	$code     = kdx_text( $query, 'kode' );
	echo '<div class="wrap"><h1>KomikDex Uploader</h1>';
	if ( isset( $messages[ $message ] ) ) {
		printf( '<div class="notice notice-%s"><p>%s</p></div>', esc_attr( $messages[ $message ][0] ), esc_html( $messages[ $message ][1] ) );
	}
	if ( ! kdx_supported() ) {
		echo '<div class="notice notice-warning"><p>Tema yang aktif tidak punya daftar manga Themesia (MangaReader atau MangaStream), jadi chapter belum bisa diunggah ke situs ini.</p></div>';
	}
	if ( '' !== $code ) {
		kdx_show_request( $code );
	}
	kdx_show_devices( 'terhubung' === $message );
	if ( current_user_can( 'manage_options' ) ) {
		kdx_show_settings();
		kdx_show_checkup();
	}
	echo '</div>';
}

function kdx_show_request( $code ) {
	$login = kdx_find_login( $code );
	if ( ! $login ) {
		echo '<div class="notice notice-error"><p>Kode itu tidak ditemukan atau sudah kedaluwarsa. Mulai lagi dari aplikasinya.</p></div>';
		return;
	}
	if ( ! kdx_may_upload( wp_get_current_user() ) ) {
		echo '<div class="notice notice-error"><p>Akunmu tidak punya izin mengunggah di situs ini. Minta peran Penulis ke adminnya.</p></div>';
		return;
	}
	echo '<div class="card"><h2>Izinkan aplikasi ini mengunggah chapter?</h2>';
	printf( '<p>Komputer: <strong>%s</strong><br>Akun: <strong>%s</strong></p>', esc_html( $login->name ), esc_html( wp_get_current_user()->display_name ) );
	printf( '<p>Pastikan kode ini sama dengan yang tampil di aplikasi:</p><p style="font-size:28px;letter-spacing:2px;margin:12px 0"><code style="font-size:inherit">%s</code></p>', esc_html( kdx_show_code( $login->code ) ) );
	echo '<p>Kalau kamu tidak sedang masuk dari aplikasi KomikDex, pilih Tolak.</p>';
	kdx_form( 'kdx_decide' );
	printf( '<input type="hidden" name="kode" value="%s">', esc_attr( $login->code ) );
	echo '<p><button class="button button-primary" name="izinkan" value="1">Izinkan</button> <button class="button">Tolak</button></p></form></div>';
}

/** `$expected`: the app was just allowed, and gets its token in a few seconds. */
function kdx_show_devices( $expected ) {
	global $wpdb;
	$table = kdx_table( 'tokens' );
	$all   = current_user_can( 'manage_options' );
	$rows  = $all
		? $wpdb->get_results( "SELECT * FROM $table ORDER BY used DESC" )
		: $wpdb->get_results( $wpdb->prepare( "SELECT * FROM $table WHERE user_id = %d ORDER BY used DESC", get_current_user_id() ) );
	echo '<h2>Komputer yang terhubung</h2>';
	if ( ! $rows ) {
		echo $expected
			? '<p>Komputermu muncul di sini begitu aplikasinya selesai masuk.</p>'
			: '<p>Belum ada. Buka KomikDex Desktop, tambahkan situs ini, lalu izinkan di sini.</p>';
		return;
	}
	echo '<table class="widefat striped" style="max-width:760px"><thead><tr><th scope="col">Komputer</th><th scope="col">Akun</th><th scope="col">Terakhir dipakai</th><td></td></tr></thead><tbody>';
	foreach ( $rows as $row ) {
		$user = get_userdata( $row->user_id );
		printf( '<tr><td>%s</td><td>%s</td><td>%s yang lalu</td><td>', esc_html( $row->name ), esc_html( $user ? $user->display_name : '' ), esc_html( human_time_diff( $row->used ) ) );
		kdx_form( 'kdx_disconnect' );
		printf( '<input type="hidden" name="id" value="%d"><button class="button button-small" aria-label="Putuskan %s">Putuskan</button></form></td></tr>', (int) $row->id, esc_attr( $row->name ) );
	}
	echo '</tbody></table>';
}

function kdx_show_settings() {
	echo '<h2>Judul post chapter</h2>';
	kdx_form( 'kdx_settings' );
	printf( '<p><label for="kdx-judul">Format judul</label><br><input id="kdx-judul" class="regular-text" name="judul" value="%s"></p>', esc_attr( get_option( 'kdx_title', '{manga} Chapter {nomor}' ) ) );
	echo '<p class="description">{manga} diganti judul manganya, {nomor} diganti nomor chapternya.</p><p><button class="button">Simpan</button></p></form>';
}

/** How the site's own chapters look, to compare with those made by the app. */
function kdx_show_checkup() {
	$own    = kdx_newest_chapter();
	$theme  = wp_get_theme();
	$report = array(
		'Plugin: ' . KDX_VERSION . ', WordPress: ' . get_bloginfo( 'version' ) . ', PHP: ' . PHP_VERSION,
		'Tema: ' . $theme->get( 'Name' ) . ' ' . $theme->get( 'Version' ) . ( kdx_supported() ? ' (didukung)' : ' (tidak didukung)' ),
		'Batas per halaman: ' . size_format( kdx_max_page_bytes() ),
	);
	if ( $own ) {
		$report[] = 'Chapter terbaru: ' . $own->post_title;
		$report[] = 'Kategori: ' . implode( ', ', wp_get_post_categories( $own->ID, array( 'fields' => 'names' ) ) );
		foreach ( get_post_meta( $own->ID ) as $name => $values ) {
			$report[] = $name . ' = ' . mb_substr( $values[0], 0, 80 );
		}
		$report[] = 'Isi: ' . mb_substr( $own->post_content, 0, 300 );
	} else {
		$report[] = 'Chapter terbaru: belum ada';
	}
	echo '<h2>Pemeriksaan situs</h2><p>Kalau chapter dari aplikasi tidak tampil dengan benar, kirim isi kotak ini waktu melapor. Periksa dulu, dan hapus kalau ada yang tidak mau kamu bagikan.</p>';
	printf( '<textarea readonly rows="12" class="large-text code" style="max-width:760px" aria-label="Pemeriksaan situs">%s</textarea>', esc_textarea( implode( "\n", $report ) ) );
}
